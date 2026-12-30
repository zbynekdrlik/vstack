use super::*;
use std::net::TcpListener;
use std::sync::Arc;

const BGRA: u32 = u32::from_le_bytes(*b"BGRA");
const RGBA: u32 = u32::from_le_bytes(*b"RGBA");
const UYVY: u32 = u32::from_le_bytes(*b"UYVY");
const YUYV: u32 = u32::from_le_bytes(*b"YUYV");

fn rect(x: u32, y: u32, w: u32, h: u32) -> Rect {
    Rect { x, y, w, h }
}

/// A BGRA picture whose pixel (x, y) is [x, y, tag, 255].
fn coords(width: u32, height: u32, tag: u8) -> Vec<u8> {
    let mut v = Vec::with_capacity((width * height * 4) as usize);
    for y in 0..height {
        for x in 0..width {
            v.extend_from_slice(&[x as u8, y as u8, tag, 255]);
        }
    }
    v
}

fn px(buf: &[u8], stride: usize, x: u32, y: u32) -> [u8; 4] {
    let i = y as usize * stride + x as usize * 4;
    buf[i..i + 4].try_into().unwrap()
}

#[test]
fn layout_3_on_a_1080p_screen_is_a_1440x810_camera_over_four_480x270_tiles() {
    let l = layout(1920, 1080);
    assert_eq!(l.camera, rect(240, 0, 1440, 810));
    assert_eq!(
        l.tiles,
        [
            rect(0, 810, 480, 270),
            rect(480, 810, 480, 270),
            rect(960, 810, 480, 270),
            rect(1440, 810, 480, 270)
        ]
    );
    assert_eq!(l.tile_row, rect(0, 810, 1920, 270));
}

#[test]
fn layout_3_scales_with_the_screen() {
    let l = layout(1280, 720);
    assert_eq!(l.camera, rect(160, 0, 960, 540));
    assert_eq!(l.tiles[3], rect(960, 540, 320, 180));
    assert_eq!(l.tile_row, rect(0, 540, 1280, 180));
}

#[test]
fn a_1080p_screen_is_all_layout() {
    let l = layout(1920, 1080);
    assert_eq!(l.band, rect(0, 0, 1920, 810));
    assert_eq!(l.rest, [rect(1920, 0, 0, 1080), rect(0, 1080, 1920, 0)]);
}

#[test]
fn a_bigger_screen_keeps_the_1080p_layout_at_its_top_left() {
    let big = layout(3840, 2160);
    let hd = layout(1920, 1080);
    assert_eq!(
        (big.camera, big.tiles, big.tile_row, big.panels, big.band),
        (hd.camera, hd.tiles, hd.tile_row, hd.panels, hd.band)
    );
    assert_eq!(
        big.rest,
        [rect(1920, 0, 1920, 1080), rect(0, 1080, 3840, 1080)]
    );
    // only one side bigger: the area stays 1080p
    assert_eq!(layout(2560, 1080).camera, hd.camera);
    assert_eq!(
        layout(2560, 1080).rest,
        [rect(1920, 0, 640, 1080), rect(0, 1080, 2560, 0)]
    );
    assert_eq!(
        layout(1920, 1200).rest,
        [rect(1920, 0, 0, 1080), rect(0, 1080, 1920, 120)]
    );
}

#[test]
fn a_screen_of_another_shape_gets_a_16_by_9_area_so_nothing_is_stretched() {
    // 5:4: the area is as wide as the screen
    let l = layout(1280, 1024);
    assert_eq!(l.camera, rect(160, 0, 960, 540));
    assert_eq!(l.tile_row, rect(0, 540, 1280, 180));
    assert_eq!(l.rest, [rect(1280, 0, 0, 720), rect(0, 720, 1280, 304)]);
    // wider than 16:9: the area is as high as the screen
    let l = layout(1600, 720);
    assert_eq!(l.camera, rect(160, 0, 960, 540));
    assert_eq!(l.rest, [rect(1280, 0, 320, 720), rect(0, 720, 1600, 0)]);
    // portrait
    let l = layout(1080, 1920);
    assert_eq!(l.band, rect(0, 0, 1080, 456));
    assert_eq!(l.rest, [rect(1080, 0, 0, 607), rect(0, 607, 1080, 1313)]);
}

#[test]
fn the_tiles_are_ableset_camera_info_pvw_pgm_from_the_interkom_quadrants() {
    // strih-snv "Interkom": PVW top left, PGM top right, Camera info bottom left, Ableset bottom right
    assert_eq!(TILE_QUADRANTS, [(1, 1), (0, 1), (0, 0), (1, 0)]);
    assert_eq!(quadrant(1920, 1080, (0, 0)), rect(0, 0, 960, 540));
    assert_eq!(quadrant(1920, 1080, (1, 0)), rect(960, 0, 960, 540));
    assert_eq!(quadrant(1920, 1080, (0, 1)), rect(0, 540, 960, 540));
    assert_eq!(quadrant(1920, 1080, (1, 1)), rect(960, 540, 960, 540));
}

/// The capture card's limited range fills the monitor's: black is black, white is white.
#[test]
fn black_and_white_reach_the_ends_of_the_monitor_s_range() {
    assert_eq!(bt709(16, 128, 128), [0, 0, 0, 255]);
    assert_eq!(bt709(235, 128, 128), [255, 255, 255, 255]);
    // below black and above white stay at the ends
    assert_eq!(bt709(0, 128, 128), [0, 0, 0, 255]);
    assert_eq!(bt709(255, 128, 128), [255, 255, 255, 255]);
    assert_eq!(bt709(126, 128, 128), [128, 128, 128, 255]);
}

#[test]
fn every_yuv_pixel_is_bt_709_to_the_nearest_code() {
    for y in 0..=255u8 {
        for u in 0..=255u8 {
            for v in 0..=255u8 {
                let l = (f64::from(y) - 16.0) / 219.0;
                let (cb, cr) = (
                    (f64::from(u) - 128.0) / 224.0,
                    (f64::from(v) - 128.0) / 224.0,
                );
                let r = l + 1.5748 * cr;
                let b = l + 1.8556 * cb;
                let g = (l - 0.2126 * r - 0.0722 * b) / 0.7152;
                let want = [b, g, r].map(|c| (c * 255.0).clamp(0.0, 255.0));
                let got = bt709(y, u, v);
                for (c, w) in got.iter().zip(want) {
                    assert!(
                        (f64::from(*c) - w).abs() < 0.51,
                        "y {y} u {u} v {v}: {got:?}"
                    );
                }
            }
        }
    }
}

#[test]
fn a_yuv_pair_reads_alike_in_either_byte_order() {
    let uyvy = [90u8, 60, 200, 180];
    let yuyv = [60u8, 90, 180, 200];
    for (data, fourcc) in [(&uyvy[..], UYVY), (&yuyv[..], YUYV)] {
        let p = Picture {
            data,
            width: 2,
            height: 1,
            stride: 4,
            fourcc,
        };
        let f = Format::of(fourcc);
        assert_eq!(sample(&p, f, 0, 0), bt709(60, 90, 200));
        assert_eq!(sample(&p, f, 1, 0), bt709(180, 90, 200));
    }
}

#[test]
fn a_yuv_pixel_is_read_from_its_own_row_and_macropixel() {
    // 4x2 UYVY with a padded stride: grey macropixels (U = V = 128), luma 10 * (pixel + 1)
    let mut data = Vec::new();
    for row in [[10u8, 20, 30, 40], [50, 60, 70, 80]] {
        data.extend_from_slice(&[128, row[0], 128, row[1], 128, row[2], 128, row[3], 0, 0]);
    }
    let p = Picture {
        data: &data,
        width: 4,
        height: 2,
        stride: 10,
        fourcc: UYVY,
    };
    for (i, luma) in [10u8, 20, 30, 40, 50, 60, 70, 80].into_iter().enumerate() {
        let (x, y) = (i as u32 % 4, i as u32 / 4);
        let got = sample(&p, Format::Uyvy, x, y);
        assert_eq!(got, bt709(luma, 128, 128), "({x}, {y})");
    }
}

#[test]
fn rgb_pixels_pass_or_swap_and_unknown_fourccs_read_as_uyvy() {
    let data = [10u8, 20, 30, 40];
    let p = |fourcc| Picture {
        data: &data,
        width: 1,
        height: 1,
        stride: 4,
        fourcc,
    };
    assert_eq!(sample(&p(BGRA), Format::Bgra, 0, 0), [10, 20, 30, 255]);
    assert_eq!(sample(&p(RGBA), Format::Rgba, 0, 0), [30, 20, 10, 255]);
    assert_eq!(Format::of(BGRA), Format::Bgra);
    assert_eq!(Format::of(u32::from_le_bytes(*b"BGRX")), Format::Bgra);
    assert_eq!(Format::of(RGBA), Format::Rgba);
    assert_eq!(Format::of(u32::from_le_bytes(*b"RGBX")), Format::Rgba);
    assert_eq!(Format::of(YUYV), Format::Yuyv);
    assert_eq!(Format::of(UYVY), Format::Uyvy);
    assert_eq!(Format::of(u32::from_le_bytes(*b"NV12")), Format::Uyvy);
}

#[test]
fn a_pixel_outside_the_picture_or_its_bytes_is_black() {
    let data = coords(2, 2, 9);
    let p = Picture {
        data: &data,
        width: 2,
        height: 2,
        stride: 8,
        fourcc: BGRA,
    };
    assert_eq!(sample(&p, Format::Bgra, 1, 1), [1, 1, 9, 255]);
    assert_eq!(sample(&p, Format::Bgra, 2, 0), BLACK);
    assert_eq!(sample(&p, Format::Bgra, 0, 2), BLACK);
    let short = Picture {
        data: &data[..12],
        ..p
    };
    assert_eq!(sample(&short, Format::Bgra, 1, 1), BLACK);
    let yuv = Picture {
        data: &[1, 2, 3],
        width: 2,
        height: 1,
        stride: 4,
        fourcc: UYVY,
    };
    assert_eq!(sample(&yuv, Format::Uyvy, 1, 0), BLACK);
}

#[test]
fn the_camera_is_scaled_three_quarters_nearest_neighbour_into_its_place() {
    // 8x4 -> 6x3 at (1, 1) of a 9-pixel-wide screen: x = dx * 8 / 6, y = dy * 4 / 3
    let src = coords(8, 4, 7);
    let p = Picture {
        data: &src,
        width: 8,
        height: 4,
        stride: 32,
        fourcc: BGRA,
    };
    let stride = 9 * 4;
    let mut dst = vec![0u8; stride * 5];
    draw_scaled(&p, rect(0, 0, 8, 4), &mut dst, stride, rect(1, 1, 6, 3));
    let xs = [0, 1, 2, 4, 5, 6];
    let ys = [0, 1, 2];
    for (dy, sy) in ys.iter().enumerate() {
        for (dx, sx) in xs.iter().enumerate() {
            assert_eq!(
                px(&dst, stride, 1 + dx as u32, 1 + dy as u32),
                [*sx, *sy, 7, 255],
                "dst ({dx}, {dy})"
            );
        }
    }
    // nothing outside the target rectangle is touched
    for (x, y) in [(0, 1), (7, 1), (1, 0), (1, 4), (8, 4)] {
        assert_eq!(px(&dst, stride, x, y), [0, 0, 0, 0], "({x}, {y})");
    }
}

#[test]
fn a_scaled_draw_stops_where_the_destination_ends_and_skips_an_empty_target() {
    let src = coords(4, 4, 1);
    let p = Picture {
        data: &src,
        width: 4,
        height: 4,
        stride: 16,
        fourcc: BGRA,
    };
    let mut dst = vec![0u8; 16 * 2];
    draw_scaled(&p, rect(0, 0, 4, 4), &mut dst, 16, rect(0, 0, 4, 4));
    assert_eq!(px(&dst, 16, 3, 1), [3, 1, 1, 255]);
    let mut untouched = vec![0u8; 64];
    draw_scaled(&p, rect(0, 0, 4, 4), &mut untouched, 16, rect(0, 0, 0, 4));
    draw_scaled(&p, rect(0, 0, 4, 4), &mut untouched, 16, rect(0, 0, 4, 0));
    assert!(untouched.iter().all(|&b| b == 0));
}

/// Bytes that differ everywhere, so a pixel read from the wrong place shows.
fn noise(len: usize, seed: u32) -> Vec<u8> {
    let mut s = seed.wrapping_mul(2_654_435_761) | 1;
    (0..len)
        .map(|_| {
            s ^= s << 13;
            s ^= s >> 17;
            s ^= s << 5;
            (s >> 7) as u8
        })
        .collect()
}

/// [`draw_scaled`] one pixel at a time through [`sample`]: what the row path must give.
fn draw_by_sample(src: &Picture, from: Rect, dst: &mut [u8], dst_stride: usize, to: Rect) {
    let format = Format::of(src.fourcc);
    for dy in 0..to.h {
        for dx in 0..to.w {
            let (sx, sy) = (from.x + dx * from.w / to.w, from.y + dy * from.h / to.h);
            let i = (to.y + dy) as usize * dst_stride + (to.x + dx) as usize * 4;
            dst[i..i + 4].copy_from_slice(&sample(src, format, sx, sy));
        }
    }
}

#[test]
fn a_scaled_draw_gives_the_pixels_of_one_by_one_sampling() {
    // 37x23 with 12 padding bytes a row and three rows' bytes past the last row: a column or row
    // read past the picture would pick those up instead of black
    let (w, h) = (37u32, 23u32);
    let cases = [
        (rect(0, 0, 37, 23), rect(2, 1, 27, 17)), // 3/4, like the camera
        (rect(18, 11, 19, 12), rect(0, 0, 9, 6)), // a quadrant halved, odd start row
        (rect(3, 2, 10, 7), rect(1, 3, 29, 20)),  // enlarged
        (rect(30, 0, 12, 23), rect(0, 0, 12, 23)), // right edge past the picture
        (rect(0, 20, 37, 6), rect(0, 0, 37, 6)),  // bottom edge past the picture
        (rect(36, 22, 1, 1), rect(5, 5, 3, 2)), // the last pixel; in UYVY/YUYV x 36's pair ends in the padding, so its V is a padding byte
    ];
    for fourcc in [UYVY, YUYV, BGRA, RGBA] {
        let bpp = if Format::of(fourcc) == Format::Bgra || Format::of(fourcc) == Format::Rgba {
            4
        } else {
            2
        };
        let stride = w * bpp + 12;
        let data = noise((stride * (h + 3)) as usize, fourcc);
        let p = Picture {
            data: &data,
            width: w,
            height: h,
            stride,
            fourcc,
        };
        for (i, &(from, to)) in cases.iter().enumerate() {
            let dst_stride = 40 * 4;
            let mut got = noise(dst_stride * 30, 7);
            let mut want = got.clone();
            draw_scaled(&p, from, &mut got, dst_stride, to);
            draw_by_sample(&p, from, &mut want, dst_stride, to);
            assert!(got == want, "fourcc {fourcc:08x} case {i}");
        }
        // bytes that end inside the last row: its pixels past the end go black, as sampled
        let short = Picture {
            data: &data[..(stride * (h - 1) + w * bpp / 2) as usize],
            ..p
        };
        let (from, to) = (rect(0, 0, w, h), rect(0, 0, w, h));
        let mut got = vec![9u8; (w * 4 * h) as usize];
        let mut want = got.clone();
        draw_scaled(&short, from, &mut got, (w * 4) as usize, to);
        draw_by_sample(&short, from, &mut want, (w * 4) as usize, to);
        assert!(got == want, "fourcc {fourcc:08x} short");
    }
}

#[test]
fn a_row_is_converted_whole_when_its_bytes_reach_the_last_column() {
    // UYVY 6 wide: columns 0, 3, 5 read the pairs at bytes 0, 4, 8, so a row needs 12 bytes
    let c = Columns::new(Format::Uyvy, 6, &[0, 3, 5]).unwrap();
    assert_eq!(c.groups, [(0, 1), (4, 7), (8, 11)]);
    assert_eq!(c.need, 12);
    // two rows of 16 bytes and row 2's 12 bytes, which lie past the picture
    let data = [0u8; 16 * 2 + 12];
    let p = Picture {
        data: &data,
        width: 6,
        height: 2,
        stride: 16,
        fourcc: UYVY,
    };
    assert_eq!(c.source_row(&p, 1).map(<[u8]>::len), Some(12));
    let short = Picture {
        data: &data[..16 + 11],
        ..p
    };
    assert_eq!(c.source_row(&short, 1), None);
    assert_eq!(c.source_row(&p, 2), None);
    // YUYV: the lumas are bytes 0 and 2 of the pair
    let c = Columns::new(Format::Yuyv, 6, &[1, 4]).unwrap();
    assert_eq!(c.groups, [(0, 2), (8, 8)]);
    // BGRA: column 2 is bytes 8..12
    let c = Columns::new(Format::Bgra, 3, &[2, 0]).unwrap();
    assert_eq!(c.groups, [(8, 8), (0, 0)]);
    assert_eq!(c.need, 12);
    // a column outside the picture: every row goes pixel by pixel
    assert!(Columns::new(Format::Bgra, 3, &[0, 3]).is_none());
    // the camera: every row of a 1080p YUYV picture (3840 bytes) holds all 1440 columns
    let xs: Vec<u32> = (0..1440).map(|dx| dx * 1920 / 1440).collect();
    assert_eq!(Columns::new(Format::Yuyv, 1920, &xs).unwrap().need, 3840);
    assert_eq!(Columns::new(Format::Yuyv, 3, &[]).unwrap().need, 0);
}

/// The row that `draw_scaled` converts for `to_w` columns out of `from_w`, and how much of it goes
/// four pixels at a time.
fn row_at_once(fourcc: u32, width: u32, from_w: u32, to_w: u32) -> (Vec<[u8; 4]>, usize) {
    let format = Format::of(fourcc);
    let xs: Vec<u32> = (0..to_w).map(|dx| dx * from_w / to_w).collect();
    let columns = Columns::new(format, width, &xs).unwrap();
    let mut out = vec![[0u8; 4]; to_w as usize];
    let line = noise(width as usize * 2, fourcc);
    let done = columns.convert_fours(&line, &mut out);
    (out, done)
}

/// vstack#205: pixel by pixel the camera's picture took 10.9 ms on the cameras' processor.
#[test]
fn the_camera_and_the_tiles_are_converted_four_pixels_at_a_time() {
    for fourcc in [YUYV, UYVY] {
        // the camera, three quarters of 1920
        assert_eq!(row_at_once(fourcc, 1920, 1920, 1440).1, 1440);
        // a tile, half of the interkom's quadrant
        assert_eq!(row_at_once(fourcc, 1920, 960, 480).1, 480);
        // the last ones of a row that is no multiple of four are left to the single pixels
        assert_eq!(row_at_once(fourcc, 1920, 1440, 1083).1, 1080);
        // four pixels that lie further apart than one load of 16 bytes
        assert_eq!(row_at_once(fourcc, 1920, 1920, 480).1, 0);
        // a row shorter than one load
        assert_eq!(row_at_once(fourcc, 8, 8, 8).1, 8);
        assert_eq!(row_at_once(fourcc, 6, 6, 4).1, 0);
    }
}

/// Every luma with many chromas, the ends of the range among them.
#[test]
fn four_pixels_at_a_time_give_the_same_codes_as_one() {
    let some = || (0..=255u8).step_by(5);
    for fourcc in [YUYV, UYVY] {
        for (u, v) in some().flat_map(|u| some().map(move |v| (u, v))) {
            let line: Vec<u8> = (0..=255u8)
                .step_by(2)
                .flat_map(|y| match Format::of(fourcc) {
                    Format::Yuyv => [y, u, y + 1, v],
                    _ => [u, y, v, y + 1],
                })
                .collect();
            let xs: Vec<u32> = (0..256).collect();
            let columns = Columns::new(Format::of(fourcc), 256, &xs).unwrap();
            let mut out = vec![[0u8; 4]; 256];
            assert_eq!(columns.convert_fours(&line, &mut out), 256);
            for (y, got) in (0..=255u8).zip(&out) {
                assert_eq!(*got, bt709(y, u, v), "y {y} u {u} v {v}");
            }
        }
    }
}

/// The places each four pixels read, at the start and at the end of a row.
#[test]
fn four_pixels_read_their_own_places_and_nothing_past_the_row() {
    // YUYV 12 wide (24 bytes), three quarters: columns 0 1 2 4, 5 6 8 9, and one of its own, 10
    let xs: Vec<u32> = (0..9).map(|dx| dx * 12 / 9).collect();
    let c = Columns::new(Format::Yuyv, 12, &xs).unwrap();
    assert_eq!(c.fours.len(), 2);
    assert_eq!(c.fours[0].at, 0);
    let no = 0x80;
    assert_eq!(
        c.fours[0].yu,
        [0, no, 1, no, 2, no, 1, no, 4, no, 5, no, 8, no, 9, no]
    );
    assert_eq!(
        c.fours[0].yv,
        [0, no, 3, no, 2, no, 3, no, 4, no, 7, no, 8, no, 11, no]
    );
    // from byte 8 on: 16 bytes end with the row
    assert_eq!(c.fours[1].at, 8);
    assert_eq!(
        c.fours[1].yu,
        [2, no, 1, no, 4, no, 5, no, 8, no, 9, no, 10, no, 9, no]
    );
    // UYVY 10 wide, one to one: columns 4 to 7 begin at byte 8, and the row ends at byte 20
    let xs: Vec<u32> = (0..10).collect();
    let c = Columns::new(Format::Uyvy, 10, &xs).unwrap();
    assert_eq!(c.need, 20);
    assert_eq!(c.fours.iter().map(|f| f.at).collect::<Vec<_>>(), [0, 4]);
    assert_eq!(
        c.fours[1].yv,
        [5, no, 6, no, 7, no, 6, no, 9, no, 10, no, 11, no, 10, no]
    );
    // RGB goes pixel by pixel
    assert!(Columns::new(Format::Bgra, 10, &xs)
        .unwrap()
        .fours
        .is_empty());
}

#[test]
fn each_tile_shows_its_interkom_quadrant_halved() {
    // a 16x8 interkom: quadrant tags 1 TL, 2 TR, 3 BL, 4 BR; pixel = [x, y, tag]
    let mut src = Vec::new();
    for y in 0..8u32 {
        for x in 0..16u32 {
            let tag = 1 + (x / 8) + 2 * (y / 4);
            src.extend_from_slice(&[x as u8, y as u8, tag as u8, 255]);
        }
    }
    let p = Picture {
        data: &src,
        width: 16,
        height: 8,
        stride: 64,
        fourcc: BGRA,
    };
    // a 16x9 screen: tiles 4x2 in rows 7..9
    let l = layout(16, 9);
    let stride = 16 * 4;
    let mut row = vec![0u8; stride * l.tile_row.h as usize];
    draw_tiles(&p, &l, &mut row, stride);
    // left to right: Ableset (BR, 4), Camera info (BL, 3), PVW (TL, 1), PGM (TR, 2)
    for (tile, (tag, qx, qy)) in [(4u8, 8u32, 4u32), (3, 0, 4), (1, 0, 0), (2, 8, 0)]
        .into_iter()
        .enumerate()
    {
        for dy in 0..2u32 {
            for dx in 0..4u32 {
                assert_eq!(
                    px(&row, stride, tile as u32 * 4 + dx, dy),
                    [(qx + 2 * dx) as u8, (qy + 2 * dy) as u8, tag, 255],
                    "tile {tile} ({dx}, {dy})"
                );
            }
        }
    }
}

#[test]
fn the_mailbox_hands_the_newest_buffer_over_once_and_gives_one_back() {
    let m = Mailbox::default();
    let mut seen = 0;
    let mut out = vec![9u8];
    assert!(!m.take_newer(&mut seen, &mut out), "nothing put yet");
    let mut a = vec![1u8, 1];
    m.put(&mut a);
    assert!(a.is_empty(), "the producer gets the slot's old buffer back");
    let mut b = vec![2u8, 2];
    m.put(&mut b);
    assert_eq!(b, vec![1, 1], "the unread buffer comes back to be reused");
    assert!(m.take_newer(&mut seen, &mut out));
    assert_eq!((seen, out.clone()), (2, vec![2, 2]));
    assert!(!m.take_newer(&mut seen, &mut out), "taken once");
    let mut c = vec![3u8];
    m.put(&mut c);
    assert_eq!(
        c,
        vec![9],
        "the consumer's old buffer goes round to the producer"
    );
    assert!(m.take_newer(&mut seen, &mut out));
    assert_eq!((seen, out), (3, vec![3]));
}

#[test]
fn the_mailbox_works_across_threads() {
    let m = Arc::new(Mailbox::default());
    let producer = {
        let m = Arc::clone(&m);
        std::thread::spawn(move || {
            for i in 1..=50u8 {
                let mut buf = vec![i; 4];
                m.put(&mut buf);
            }
        })
    };
    producer.join().unwrap();
    let (mut seen, mut out) = (0, Vec::new());
    assert!(m.take_newer(&mut seen, &mut out));
    assert_eq!((seen, out), (50, vec![50; 4]));
}

#[test]
fn the_mailbox_hands_over_while_both_sides_run() {
    let m = Arc::new(Mailbox::default());
    let producer = {
        let m = Arc::clone(&m);
        std::thread::spawn(move || {
            for i in 1..=3000u32 {
                let mut buf = i.to_le_bytes().to_vec();
                m.put(&mut buf);
                if i % 100 == 0 {
                    std::thread::yield_now();
                }
            }
        })
    };
    let (mut seen, mut out, mut last, mut takes) = (0u64, Vec::new(), 0u32, 0);
    let start = Instant::now();
    while last < 3000 {
        assert!(start.elapsed() < Duration::from_secs(10), "stuck at {last}");
        if m.take_newer(&mut seen, &mut out) {
            let got = u32::from_le_bytes(out[..4].try_into().unwrap());
            // always newer than the last one taken, and the buffer that sequence number put
            assert!(got > last, "{got} after {last}");
            assert_eq!(seen, u64::from(got));
            (last, takes) = (got, takes + 1);
        }
    }
    producer.join().unwrap();
    assert!(takes >= 1);
    assert!(!m.take_newer(&mut seen, &mut out), "the last one was taken");
}

#[test]
fn a_failing_screen_is_logged_at_once_then_every_300th_time() {
    let logged: Vec<u64> = (1..=901).filter(|&n| write_error_due(n)).collect();
    assert_eq!(logged, [1, 300, 600, 900]);
}

#[test]
fn the_feeds_run_only_while_a_monitor_is_connected() {
    assert_eq!(feed_change(true, false), FeedChange::Start);
    assert_eq!(feed_change(false, true), FeedChange::Stop);
    assert_eq!(feed_change(true, true), FeedChange::Keep);
    assert_eq!(feed_change(false, false), FeedChange::Keep);
}

/// vstack#205: a picture that is not asked for is not decoded, so the tiles ask ten times a second.
#[test]
fn a_tile_picture_is_asked_for_every_100_ms() {
    let t0 = Instant::now();
    let ms = |n| t0 + Duration::from_millis(n);
    // the first at once
    assert_eq!(tile_wait(None, t0), Duration::ZERO);
    assert_eq!(tile_wait(Some(t0), t0), Duration::from_millis(100));
    assert_eq!(tile_wait(Some(t0), ms(70)), Duration::from_millis(30));
    assert_eq!(tile_wait(Some(t0), ms(100)), Duration::ZERO);
    assert_eq!(tile_wait(Some(t0), ms(2000)), Duration::ZERO);
    // a clock that went back waits no longer than between two
    assert_eq!(tile_wait(Some(ms(50)), ms(10)), Duration::from_millis(100));
}

#[test]
fn the_screen_is_shown_with_each_camera_picture_and_soon_without_one() {
    let ms = Duration::from_millis;
    // the first turn, and each second
    assert!(show_due(false, false, None));
    assert!(show_due(false, false, Some(ms(1000))));
    assert!(!show_due(false, false, Some(ms(999))));
    // a camera picture at once
    assert!(show_due(true, false, Some(ms(1))));
    // new tiles and panels ride on the next camera picture, or go alone after 100 ms
    assert!(!show_due(false, true, Some(ms(99))));
    assert!(show_due(false, true, Some(ms(100))));
}

/// vstack#178: a showing is the whole screen, so tiles that come between two camera pictures make
/// none of their own: 30 a second, not 60.
#[test]
fn tiles_and_panels_wait_for_a_camera_picture() {
    let ms = Duration::from_millis;
    let mut sc = Screen::new(1920, 1080);
    let t0 = Instant::now();
    assert!(sc.turn(t0, false, false), "the first turn");
    assert!(sc.turn(t0 + ms(10), true, false));
    assert!(!sc.turn(t0 + ms(20), false, false), "nothing new");
    assert!(!sc.turn(t0 + ms(25), false, true));
    assert!(sc.turn(t0 + ms(43), true, false), "the camera takes them");
    assert!(!sc.turn(t0 + ms(50), false, false), "nothing new");
    // without the camera they go 100 ms after the last showing, also when newer ones come
    assert!(!sc.turn(t0 + ms(110), false, true));
    assert!(!sc.turn(t0 + ms(142), false, true));
    assert!(sc.turn(t0 + ms(143), false, false));
    assert!(
        !sc.turn(t0 + ms(243), false, false),
        "nothing waits after it"
    );
    // each second in any case
    assert!(!sc.turn(t0 + ms(1142), false, false));
    assert!(sc.turn(t0 + ms(1143), false, false));
    // a new showing: nothing is on the screen yet
    sc.restart();
    assert!(sc.turn(t0 + ms(1144), false, false));
}

/// What the parts of `sc` make of a screen that was full of 9.
fn drawn(sc: &Screen, w: u32, h: u32) -> Vec<u8> {
    let stride = w as usize * 4;
    let mut page = vec![9; stride * h as usize];
    for part in sc.parts().unwrap() {
        part.draw(&mut page, stride).unwrap();
    }
    page
}

/// vstack#178: whatever the page held before, the parts leave nothing of it.
#[test]
fn the_parts_are_the_whole_screen() {
    // 1918 wide: two rows below the layout; 2000 wide: a column beside it
    for (w, h) in [(1920, 1080), (1918, 1080), (2000, 1080)] {
        let mut sc = Screen::new(w, h);
        let row = tile_row_stride(&sc.lay);
        assert_eq!(sc.canvas.len(), (w * h * 4) as usize);
        assert!(drawn(&sc, w, h).iter().all(|&b| b == 0), "{w}: black first");
        sc.canvas.fill(5);
        sc.tiles = vec![7; row * sc.lay.tile_row.h as usize];
        assert!(sc.whole_tiles());
        let page = drawn(&sc, w, h);
        let (band, tiles) = (sc.lay.band, sc.lay.tile_row);
        for y in [0, band.h - 1, band.h, band.h + tiles.h - 1, h - 1] {
            for x in [0, band.w - 1, w - 1] {
                let want = match (x < band.w, y < band.h, y < band.h + tiles.h) {
                    (true, true, _) => 5,
                    (true, false, true) => 7,
                    _ => 0,
                };
                assert_eq!(px(&page, sc.stride, x, y), [want; 4], "{w}: {x}, {y}");
            }
        }
        assert!(!page.contains(&9), "{w}");
        // a block that is no whole row is never shown
        sc.tiles.pop();
        assert!(!sc.whole_tiles());
        assert_eq!(px(&drawn(&sc, w, h), sc.stride, 0, tiles.y), [0; 4]);
        sc.restart();
        assert!(sc.tiles.is_empty() && sc.canvas.iter().all(|&b| b == 0));
    }
    // a screen too small for a tile row never takes an empty block as one
    let tiny = Screen::new(2, 2);
    assert!(!tiny.whole_tiles());
}

fn faces(activity: &str, list: &[(u32, u32, u32, u32)], locked: Option<usize>) -> Faces {
    Faces {
        activity: activity.into(),
        faces: list
            .iter()
            .map(|&(x, y, width, height)| Face {
                x,
                y,
                width,
                height,
            })
            .collect(),
        locked,
    }
}

#[test]
fn the_locked_face_is_green_holding_yellow_searching_and_the_others_thin_white() {
    let f = faces("holding", &[(0, 0, 10, 10), (20, 0, 10, 10)], Some(1));
    assert_eq!(face_style(&f, 1), Some((GREEN, LOCKED_LINE)));
    assert_eq!(face_style(&f, 0), Some((WHITE, OTHER_LINE)));
    let s = Faces {
        activity: "searching".into(),
        ..f.clone()
    };
    assert_eq!(face_style(&s, 1), Some((YELLOW, LOCKED_LINE)));
    assert_eq!(face_style(&s, 0), Some((WHITE, OTHER_LINE)));
    for activity in ["off", "waiting", "noface", "anything"] {
        let o = Faces {
            activity: activity.into(),
            ..f.clone()
        };
        assert_eq!(face_style(&o, 1), None, "{activity}");
        assert_eq!(face_style(&o, 0), None, "{activity}");
    }
    assert_eq!((LOCKED_LINE, OTHER_LINE), (4, 2));
    assert_eq!(
        (GREEN, YELLOW, WHITE),
        ([0, 255, 0, 255], [0, 255, 255, 255], [255; 4])
    );
}

#[test]
fn a_face_maps_from_autofocus_frame_into_the_camera_picture() {
    let cam = rect(240, 0, 1440, 810);
    let face = |x, y, width, height| Face {
        x,
        y,
        width,
        height,
    };
    assert_eq!(
        face_rect(&face(960, 540, 192, 108), cam),
        Some(rect(960, 405, 144, 81))
    );
    assert_eq!(face_rect(&face(0, 0, 1920, 1080), cam), Some(cam));
    // cut at the right and bottom edges
    assert_eq!(
        face_rect(&face(1900, 1070, 100, 100), cam),
        Some(rect(1665, 802, 15, 8))
    );
    // nothing inside
    assert_eq!(face_rect(&face(1920, 0, 10, 10), cam), None);
    assert_eq!(face_rect(&face(0, 1080, 10, 10), cam), None);
    assert_eq!(face_rect(&face(10, 10, 0, 10), cam), None);
    assert_eq!(face_rect(&face(10, 10, 10, 0), cam), None);
    // a face smaller than one screen pixel
    assert_eq!(face_rect(&face(0, 0, 1, 1), cam), None);
    assert_eq!(face_rect(&face(1, 1, 1, 1), cam), Some(rect(240, 0, 1, 1)));
    assert_eq!(face_rect(&face(u32::MAX, 0, u32::MAX, 5), cam), None);
    assert_eq!(
        face_rect(&face(1900, 0, u32::MAX, 1080), cam),
        Some(rect(1665, 0, 15, 810))
    );
    // the camera's own origin counts
    assert_eq!(
        face_rect(&face(0, 0, 1920, 1080), rect(10, 20, 30, 40)),
        Some(rect(10, 20, 30, 40))
    );
}

#[test]
fn a_border_is_drawn_just_inside_its_rectangle() {
    let stride = 6 * 4;
    let mut dst = vec![0u8; stride * 5];
    draw_border(&mut dst, stride, rect(1, 1, 4, 3), WHITE, 1);
    for y in 0..5u32 {
        for x in 0..6u32 {
            let edge = (1..=4).contains(&x)
                && (1..=3).contains(&y)
                && (x == 1 || x == 4 || y == 1 || y == 3);
            let want = if edge { WHITE } else { [0; 4] };
            assert_eq!(px(&dst, stride, x, y), want, "({x}, {y})");
        }
    }
    // a line thicker than the rectangle fills it, and nothing beyond
    let mut dst = vec![0u8; stride * 5];
    draw_border(&mut dst, stride, rect(2, 1, 2, 2), GREEN, 4);
    let filled = (0..5u32)
        .flat_map(|y| (0..6u32).map(move |x| (x, y)))
        .filter(|&(x, y)| px(&dst, stride, x, y) == GREEN)
        .count();
    assert_eq!(filled, 4);
    assert_eq!(px(&dst, stride, 3, 2), GREEN);
    // a 3-pixel line on a 10x8 rectangle: the middle stays free
    let mut dst = vec![0u8; 12 * 4 * 10];
    draw_border(&mut dst, 48, rect(1, 1, 10, 8), YELLOW, 3);
    assert_eq!(px(&dst, 48, 3, 3), YELLOW);
    assert_eq!(px(&dst, 48, 4, 4), [0; 4]);
    assert_eq!(px(&dst, 48, 7, 5), [0; 4]);
    assert_eq!(px(&dst, 48, 8, 6), YELLOW);
    assert_eq!(px(&dst, 48, 10, 8), YELLOW);
    assert_eq!(px(&dst, 48, 11, 9), [0; 4]);
}

#[test]
fn a_fill_past_the_buffer_is_left_out() {
    let mut dst = vec![0u8; 4 * 4];
    fill(&mut dst, 8, rect(0, 1, 2, 5), WHITE);
    assert_eq!(dst, [vec![0u8; 8], WHITE.repeat(2)].concat());
}

#[test]
fn the_locked_face_is_drawn_over_the_others() {
    // two overlapping faces on a 1920x1080 camera at the origin, 1:1
    let cam = rect(0, 0, 1920, 1080);
    let stride = 1920 * 4;
    let mut dst = vec![0u8; stride * 40];
    let both = |locked| faces("holding", &[(0, 0, 20, 20), (10, 0, 20, 20)], locked);
    draw_faces(&both(Some(0)), cam, &mut dst, stride);
    // (15, 0) is on the top edge of both: the locked one (0) is drawn last
    assert_eq!(px(&dst, stride, 15, 0), GREEN);
    assert_eq!(px(&dst, stride, 29, 10), WHITE);
    draw_faces(&both(Some(1)), cam, &mut dst, stride);
    assert_eq!(px(&dst, stride, 15, 0), GREEN);
    assert_eq!(px(&dst, stride, 0, 10), WHITE);
    // a locked index at or past the end of the list draws the faces once, all white
    for locked in [2, 5] {
        let mut dst = vec![0u8; stride * 40];
        draw_faces(&both(Some(locked)), cam, &mut dst, stride);
        assert_eq!(px(&dst, stride, 15, 0), WHITE, "locked {locked}");
        assert_eq!(px(&dst, stride, 0, 0), WHITE, "locked {locked}");
    }
}

#[test]
fn nothing_is_drawn_while_autofocus_is_off_or_finds_nothing() {
    let cam = rect(0, 0, 1920, 1080);
    let stride = 1920 * 4;
    let mut dst = vec![0u8; stride * 30];
    draw_faces(
        &faces("off", &[(0, 0, 20, 20)], Some(0)),
        cam,
        &mut dst,
        stride,
    );
    draw_faces(&faces("holding", &[], None), cam, &mut dst, stride);
    draw_faces(
        &faces("holding", &[(1920, 0, 20, 20)], Some(0)),
        cam,
        &mut dst,
        stride,
    );
    assert!(dst.iter().all(|&b| b == 0));
}

const BODY: &str =
    r#"{"activity":"holding","faces":[{"x":812,"y":240,"width":180,"height":220}],"locked":0}"#;

fn reply(status: &str, body: &str) -> Vec<u8> {
    format!(
        "{status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{body}",
        body.len()
    )
    .into_bytes()
}

#[test]
fn a_200_with_the_agreed_json_gives_the_faces() {
    let got = parse_faces_response(&reply("HTTP/1.1 200 OK", BODY)).unwrap();
    assert_eq!(got, faces("holding", &[(812, 240, 180, 220)], Some(0)));
    let none = parse_faces_response(&reply(
        "HTTP/1.0 200 OK",
        r#"{"activity":"off","faces":[],"locked":null}"#,
    ))
    .unwrap();
    assert_eq!(none, faces("off", &[], None));
}

#[test]
fn anything_else_gives_no_faces() {
    for raw in [
        reply("HTTP/1.1 404 Not Found", BODY),
        reply("HTTP/1.1 500 Internal Server Error", BODY),
        reply("HTTP/2 200", BODY),
        reply("HTTP/1.1", BODY),
        reply("", BODY),
        reply("HTTP/1.1 200 OK", "{\"activity\":\"holding\"}"),
        reply("HTTP/1.1 200 OK", "not json"),
        BODY.as_bytes().to_vec(),
        b"HTTP/1.1 200 OK\r\n\r".to_vec(),
        [&b"\xff\xfe 200\r\n\r\n"[..], BODY.as_bytes()].concat(),
    ] {
        assert_eq!(
            parse_faces_response(&raw),
            None,
            "{}",
            String::from_utf8_lossy(&raw)
        );
    }
}

/// A one-shot autofocus on a local port: checks the request, sends `reply`, closes. Its join
/// fails when nobody connected within 2 s (a reader that never asked).
fn serve_once(reply: Vec<u8>) -> (SocketAddr, std::thread::JoinHandle<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    listener.set_nonblocking(true).unwrap();
    let server = std::thread::spawn(move || {
        let start = Instant::now();
        let mut s = loop {
            match listener.accept() {
                Ok((s, _)) => break s,
                Err(_) if start.elapsed() < Duration::from_secs(2) => {
                    std::thread::sleep(Duration::from_millis(5))
                }
                Err(e) => panic!("nobody asked: {e}"),
            }
        };
        s.set_nonblocking(false).unwrap();
        let mut req = [0u8; 512];
        let n = s.read(&mut req).unwrap();
        s.write_all(&reply).unwrap();
        String::from_utf8_lossy(&req[..n]).into_owned()
    });
    (addr, server)
}

#[test]
fn the_faces_are_fetched_from_autofocus_over_http() {
    let (addr, server) = serve_once(reply("HTTP/1.1 200 OK", BODY));
    let got = fetch_faces(addr, Duration::from_millis(500));
    assert_eq!(
        got,
        Some(faces("holding", &[(812, 240, 180, 220)], Some(0)))
    );
    let req = server.join().unwrap();
    assert!(req.starts_with("GET /api/faces HTTP/1.1\r\n"), "{req}");
    assert!(req.contains("\r\nConnection: close\r\n"), "{req}");
    assert!(req.ends_with("\r\n\r\n"), "{req}");
    assert_eq!(
        SocketAddr::from(AUTOFOCUS_ADDR),
        "127.0.0.1:8797".parse::<SocketAddr>().unwrap()
    );
}

#[test]
fn a_long_list_of_faces_is_read_whole() {
    // 40 faces: far past the 1 KiB a smaller read cap would cut, far below the 64 KiB one
    let many: Vec<String> = (0..40)
        .map(|i| format!(r#"{{"x":{},"y":100,"width":40,"height":50}}"#, i * 45))
        .collect();
    let body = format!(
        r#"{{"activity":"holding","faces":[{}],"locked":3}}"#,
        many.join(",")
    );
    assert!(body.len() > 1100, "{}", body.len());
    let (addr, server) = serve_once(reply("HTTP/1.1 200 OK", &body));
    let got = fetch_faces(addr, Duration::from_millis(500)).unwrap();
    assert_eq!((got.faces.len(), got.locked), (40, Some(3)));
    assert_eq!(got.faces[39].x, 39 * 45);
    server.join().unwrap();
}

#[test]
fn no_autofocus_or_a_bad_reply_gives_no_faces() {
    // nothing listens on a port that was just freed
    let port = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap();
    assert_eq!(fetch_faces(port, Duration::from_millis(300)), None);
    let (addr, server) = serve_once(reply("HTTP/1.1 503 Service Unavailable", BODY));
    assert_eq!(fetch_faces(addr, Duration::from_millis(500)), None);
    server.join().unwrap();
}

#[test]
fn an_autofocus_that_never_answers_costs_the_timeout_only() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    // holds the connection without a word; gives up after 2 s if nobody connects
    listener.set_nonblocking(true).unwrap();
    let hold = std::thread::spawn(move || {
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(2) {
            if let Ok((s, _)) = listener.accept() {
                std::thread::sleep(Duration::from_millis(900));
                drop(s);
                return true;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        false
    });
    let start = Instant::now();
    assert_eq!(fetch_faces(addr, Duration::from_millis(200)), None);
    assert!(
        start.elapsed() < Duration::from_millis(700),
        "{:?}",
        start.elapsed()
    );
    assert!(hold.join().unwrap(), "fetch_faces never connected");
}

/// A local server that accepts once and drips `bytes`, one every `every`, ignoring a closed peer.
fn serve_dripping(bytes: Vec<u8>, every: Duration) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        let Ok((mut s, _)) = listener.accept() else {
            return;
        };
        let mut req = [0u8; 512];
        let _ = s.read(&mut req);
        for b in bytes {
            if s.write_all(&[b]).is_err() {
                return;
            }
            std::thread::sleep(every);
        }
    });
    addr
}

#[test]
fn a_reply_that_trickles_in_costs_the_timeout_only() {
    // a whole reply, one byte every 30 ms: about 4 s in all
    let addr = serve_dripping(reply("HTTP/1.1 200 OK", BODY), Duration::from_millis(30));
    let start = Instant::now();
    assert_eq!(fetch_faces(addr, Duration::from_millis(200)), None);
    assert!(
        start.elapsed() < Duration::from_millis(400),
        "{:?}",
        start.elapsed()
    );
    // the same reply at once is read
    let (addr, server) = serve_once(reply("HTTP/1.1 200 OK", BODY));
    assert!(fetch_faces(addr, Duration::from_millis(200)).is_some());
    server.join().unwrap();
}

#[test]
fn a_reply_longer_than_any_agreed_one_is_refused() {
    // valid JSON, padded in front past 64 KiB
    let body = format!("{}{BODY}", " ".repeat(64 * 1024));
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let server = std::thread::spawn(move || {
        let (mut s, _) = listener.accept().unwrap();
        let mut req = [0u8; 512];
        let _ = s.read(&mut req);
        // the reader may hang up before it all went out
        let _ = s.write_all(&reply("HTTP/1.1 200 OK", &body));
    });
    assert_eq!(fetch_faces(addr, Duration::from_millis(500)), None);
    server.join().unwrap();
    // just under the cap it is read
    let body = format!("{}{BODY}", " ".repeat(60 * 1024));
    let (addr, server) = serve_once(reply("HTTP/1.1 200 OK", &body));
    assert!(fetch_faces(addr, Duration::from_millis(500)).is_some());
    server.join().unwrap();
}

#[test]
fn faces_older_than_a_second_are_not_drawn() {
    let at = Instant::now();
    let last = Some((faces("holding", &[], None), at));
    assert!(fresh_faces(&last, at).is_some());
    assert!(fresh_faces(&last, at + FACES_STALE).is_some());
    assert!(fresh_faces(&last, at + FACES_STALE + Duration::from_millis(1)).is_none());
    assert!(fresh_faces(&None, at).is_none());
    assert_eq!(FACES_STALE, Duration::from_secs(1));
    assert_eq!(FACES_EVERY, Duration::from_millis(250));
}

#[test]
fn autofocus_answering_or_not_is_logged_once_per_change() {
    let on = "preview: autofocus answers, layout 3 draws its faces (vstack#119)";
    let off = "preview: no faces from autofocus at 127.0.0.1:8797, layout 3 shows the camera without them (vstack#119)";
    assert_eq!(faces_log_line(None, true), Some(on));
    assert_eq!(faces_log_line(None, false), Some(off));
    assert_eq!(faces_log_line(Some(true), true), None);
    assert_eq!(faces_log_line(Some(false), false), None);
    assert_eq!(faces_log_line(Some(true), false), Some(off));
    assert_eq!(faces_log_line(Some(false), true), Some(on));
}

// ----- autofocus's side panels (/api/panels, autofocus#5) -----

/// Both panels as `/api/panels` sends them: left panel pixel (x, y) is [x, y, 1, 255] (x and y
/// truncated to a byte), the right one [x, y, 2, 255].
fn panels() -> Vec<u8> {
    let (w, h) = PANEL_SIZE;
    [coords(w, h, 1), coords(w, h, 2)].concat()
}

fn panels_reply(status: &str, extra: &str, body: &[u8]) -> Vec<u8> {
    let mut v = format!(
        "{status}\r\nx-panel-width: 240\r\nx-panel-height: 810\r\nx-panel-count: 2\r\nx-panel-format: BGRA\r\n{extra}content-length: {}\r\n\r\n",
        body.len()
    )
    .into_bytes();
    v.extend_from_slice(body);
    v
}

#[test]
fn the_panels_sit_left_and_right_of_the_camera() {
    let l = layout(1920, 1080);
    assert_eq!(l.panels, [rect(0, 0, 240, 810), rect(1680, 0, 240, 810)]);
    assert_eq!(PANEL_BYTES, 1_555_200);
    // 1366x768 holds a 1365x767 area: the panels fill it beside the camera, the rest is outside
    let l = layout(1366, 768);
    assert_eq!(l.camera, rect(171, 0, 1023, 576));
    assert_eq!(l.panels, [rect(0, 0, 171, 576), rect(1194, 0, 171, 576)]);
    assert_eq!(l.band, rect(0, 0, 1365, 576));
    assert_eq!(l.rest, [rect(1365, 0, 1, 767), rect(0, 767, 1366, 1)]);
    // an odd camera margin (1918x1080 holds a 1918x1078 area): the right panel takes the extra
    // column
    let l = layout(1918, 1080);
    assert_eq!(l.camera, rect(240, 0, 1437, 809));
    assert_eq!(l.panels, [rect(0, 0, 240, 809), rect(1677, 0, 241, 809)]);
    assert_eq!(l.rest, [rect(1918, 0, 0, 1078), rect(0, 1078, 1918, 2)]);
}

#[test]
fn a_panels_reply_is_read_with_its_tag() {
    let body = panels();
    let got = parse_panels_response(&panels_reply(
        "HTTP/1.1 200 OK",
        "ETag: \"p-17\"\r\n",
        &body,
    ));
    assert_eq!(
        got,
        Some(PanelsReply::New {
            etag: Some("\"p-17\"".into()),
            pixels: body.clone()
        })
    );
    // header names in any case, no tag
    let ok = panels_reply("HTTP/1.1 200 OK", "", &body);
    let head = std::str::from_utf8(&ok[..ok.len() - body.len()])
        .unwrap()
        .replace("x-panel-width", "X-Panel-Width");
    let raw = [head.as_bytes(), &body].concat();
    assert_eq!(
        parse_panels_response(&raw),
        Some(PanelsReply::New {
            etag: None,
            pixels: body
        })
    );
    assert_eq!(
        parse_panels_response(b"HTTP/1.1 304 Not Modified\r\netag: \"p-17\"\r\n\r\n"),
        Some(PanelsReply::Unchanged)
    );
}

#[test]
fn panels_of_another_size_or_format_are_refused() {
    let body = panels();
    let ok = panels_reply("HTTP/1.1 200 OK", "", &body);
    assert!(parse_panels_response(&ok).is_some());
    let swap = |from: &str, to: &str| {
        let head = std::str::from_utf8(&ok[..ok.len() - body.len()])
            .unwrap()
            .replace(from, to);
        [head.as_bytes(), &body].concat()
    };
    for (from, to) in [
        ("x-panel-width: 240", "x-panel-width: 241"),
        ("x-panel-height: 810", "x-panel-height: 800"),
        ("x-panel-count: 2", "x-panel-count: 1"),
        ("x-panel-format: BGRA", "x-panel-format: RGBA"),
        ("x-panel-format: BGRA", "x-panel-colours: BGRA"),
        ("HTTP/1.1 200 OK", "HTTP/1.1 404 Not Found"),
        ("HTTP/1.1 200 OK", "RTSP/1.0 200 OK"),
    ] {
        assert_eq!(parse_panels_response(&swap(from, to)), None, "{to}");
    }
    assert!(matches!(
        parse_panels_response(&swap("BGRA", "bgra")),
        Some(PanelsReply::New { .. })
    ));
    // a body one byte short or long
    for len in [PANEL_BYTES - 1, PANEL_BYTES + 1] {
        let raw = panels_reply("HTTP/1.1 200 OK", "", &vec![7u8; len]);
        assert_eq!(parse_panels_response(&raw), None, "{len}");
    }
    // a tag that would break the next request's header is dropped, the panels kept
    let raw = panels_reply("HTTP/1.1 200 OK", "etag: \"a\u{7f}b\"\r\n", &body);
    assert_eq!(
        parse_panels_response(&raw),
        Some(PanelsReply::New {
            etag: None,
            pixels: body
        })
    );
}

#[test]
fn the_panels_are_fetched_whole_and_asked_for_with_their_tag() {
    let body = panels();
    let (addr, server) = serve_once(panels_reply("HTTP/1.1 200 OK", "etag: \"p-1\"\r\n", &body));
    let got = fetch_panels(addr, Duration::from_millis(500), None);
    let req = server.join().unwrap();
    assert!(req.starts_with("GET /api/panels HTTP/1.1\r\n"), "{req}");
    assert!(!req.to_ascii_lowercase().contains("if-none-match"), "{req}");
    assert!(req.ends_with("\r\n\r\n"), "{req}");
    assert_eq!(
        got,
        Some(PanelsReply::New {
            etag: Some("\"p-1\"".into()),
            pixels: body
        })
    );
    let (addr, server) = serve_once(b"HTTP/1.1 304 Not Modified\r\n\r\n".to_vec());
    let got = fetch_panels(addr, Duration::from_millis(500), Some("\"p-1\""));
    let req = server.join().unwrap();
    assert!(req.contains("\r\nIf-None-Match: \"p-1\"\r\n"), "{req}");
    assert!(req.ends_with("\r\n\r\n"), "{req}");
    assert_eq!(got, Some(PanelsReply::Unchanged));
    // nothing listens
    let port = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap();
    assert_eq!(fetch_panels(port, Duration::from_millis(300), None), None);
    // a head of 60 KiB is still read; past 64 KiB the reply is longer than any agreed one
    for (pad, read) in [(60 * 1024, true), (70 * 1024, false)] {
        let extra = format!("x-pad: {}\r\n", "p".repeat(pad));
        let raw = panels_reply("HTTP/1.1 200 OK", &extra, &panels());
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let mut req = [0u8; 512];
            let _ = s.read(&mut req);
            // the reader may hang up before it all went out
            let _ = s.write_all(&raw);
        });
        let got = fetch_panels(addr, Duration::from_millis(500), None);
        assert_eq!(got.is_some(), read, "{pad}");
        server.join().unwrap();
    }
}

#[test]
fn panels_stay_while_confirmed_and_go_black_a_second_after_the_last_answer() {
    let t0 = Instant::now();
    let s = |ms| t0 + Duration::from_millis(ms);
    let new = |tag: &str| {
        Some(PanelsReply::New {
            etag: Some(tag.into()),
            pixels: vec![tag.len() as u8],
        })
    };
    let mut poll = PanelPoll::default();
    assert_eq!(poll.etag(), None);
    // no autofocus from the start: nothing on the screen to clear
    assert_eq!(poll.answered(None, s(0)), PanelUpdate::Keep);
    assert_eq!(poll.answered(None, s(5000)), PanelUpdate::Keep);
    assert_eq!(poll.answered(new("a"), s(5000)), PanelUpdate::Draw(vec![1]));
    assert_eq!(poll.etag(), Some("a"));
    assert_eq!(
        poll.answered(Some(PanelsReply::Unchanged), s(5900)),
        PanelUpdate::Keep
    );
    // the 304 at 5.9 s confirmed them: a miss is fine up to 6.9 s
    assert_eq!(poll.answered(None, s(6900)), PanelUpdate::Keep);
    assert_eq!(poll.etag(), Some("a"));
    assert_eq!(poll.answered(None, s(6901)), PanelUpdate::Clear);
    // blacked out once; the next read asks without a tag, so it gets whole panels
    assert_eq!(poll.etag(), None);
    assert_eq!(poll.answered(None, s(9000)), PanelUpdate::Keep);
    assert_eq!(
        poll.answered(new("bb"), s(9100)),
        PanelUpdate::Draw(vec![2])
    );
    assert_eq!(poll.etag(), Some("bb"));
    assert_eq!(poll.answered(None, s(10_100)), PanelUpdate::Keep);
    assert_eq!(poll.answered(None, s(10_101)), PanelUpdate::Clear);
}

#[test]
fn the_panels_are_copied_beside_the_camera_and_nothing_else_changes() {
    let l = layout(1920, 1080);
    let stride = 1920 * 4;
    let mut dst = vec![9u8; stride * 1080];
    draw_panels(&panels(), &l, &mut dst, stride);
    assert_eq!(px(&dst, stride, 0, 0), [0, 0, 1, 255]);
    assert_eq!(px(&dst, stride, 239, 809), [239, (809 % 256) as u8, 1, 255]);
    assert_eq!(px(&dst, stride, 1680, 0), [0, 0, 2, 255]);
    assert_eq!(
        px(&dst, stride, 1919, 809),
        [239, (809 % 256) as u8, 2, 255]
    );
    for (x, y) in [(240, 0), (1679, 809), (0, 810), (1919, 810)] {
        assert_eq!(px(&dst, stride, x, y), [9; 4], "({x}, {y})");
    }
    // a 720p screen: each 240x810 panel scaled into 160x540
    let l = layout(1280, 720);
    let stride = 1280 * 4;
    let mut dst = vec![9u8; stride * 720];
    draw_panels(&panels(), &l, &mut dst, stride);
    assert_eq!(px(&dst, stride, 159, 539), [238, (808 % 256) as u8, 1, 255]);
    assert_eq!(px(&dst, stride, 1120 + 3, 2), [4, 3, 2, 255]);
    assert_eq!(px(&dst, stride, 160, 0), [9; 4]);
}

#[test]
fn anything_but_whole_panels_blacks_them_out() {
    let l = layout(1920, 1080);
    let stride = 1920 * 4;
    for pixels in [Vec::new(), vec![5u8; PANEL_BYTES - 4]] {
        let mut dst = vec![9u8; stride * 1080];
        draw_panels(&pixels, &l, &mut dst, stride);
        for (x, y) in [(0, 0), (239, 809), (1680, 0), (1919, 809)] {
            assert_eq!(px(&dst, stride, x, y), [0, 0, 0, 255], "({x}, {y})");
        }
        for (x, y) in [(240, 0), (1679, 809), (0, 810)] {
            assert_eq!(px(&dst, stride, x, y), [9; 4], "({x}, {y})");
        }
    }
}

#[test]
fn the_panels_log_only_when_they_start_or_stop_coming() {
    let on =
        "preview: autofocus sends its panels, layout 3 shows them beside the camera (vstack#119)";
    let off = "preview: no panels from autofocus at 127.0.0.1:8797, layout 3 keeps the sides black (vstack#119)";
    assert_eq!(panels_log_line(None, true), Some(on));
    assert_eq!(panels_log_line(None, false), Some(off));
    assert_eq!(panels_log_line(Some(true), true), None);
    assert_eq!(panels_log_line(Some(false), false), None);
    assert_eq!(panels_log_line(Some(true), false), Some(off));
    assert_eq!(panels_log_line(Some(false), true), Some(on));
}

#[cfg(unix)]
mod framebuffer_write {
    use super::*;
    use std::os::unix::fs::FileExt;

    /// To the framebuffer; the same part drawn into a page of memory leaves the same bytes.
    fn write_block_at(
        f: &std::fs::File,
        block: &[u8],
        block_stride: usize,
        stride: usize,
        to: Rect,
    ) -> std::io::Result<()> {
        let part = Part::Pixels {
            rows: block,
            stride: block_stride,
            to,
        };
        let len = |f: &std::fs::File| f.metadata().map(|m| m.len() as usize);
        let mut page = file_bytes(f, len(f)?);
        page.resize(80, 0);
        let drawn = part.draw(&mut page, stride);
        let written = part.write_at(f, stride);
        assert_eq!(drawn.is_ok(), written.is_ok());
        if written.is_ok() {
            let len = len(f)?;
            assert_eq!(page[..len], file_bytes(f, len));
        }
        written
    }

    fn write_rect_at(
        f: &std::fs::File,
        canvas: &[u8],
        stride: usize,
        at: Rect,
    ) -> std::io::Result<()> {
        Part::of(canvas, stride, at)?.write_at(f, stride)
    }

    fn canvas(stride: usize, rows: usize) -> Vec<u8> {
        (0..stride * rows).map(|i| (i % 251) as u8).collect()
    }

    fn file_bytes(f: &std::fs::File, len: usize) -> Vec<u8> {
        let mut out = vec![0u8; len];
        f.read_exact_at(&mut out, 0).unwrap();
        out
    }

    #[test]
    fn a_rectangle_moves_only_its_own_bytes_to_the_framebuffer() {
        // a 5x4 screen (stride 20); the rectangle (1, 1) 3x2
        let c = canvas(20, 4);
        let f = tempfile::tempfile().unwrap();
        f.set_len(80).unwrap();
        let r = Rect {
            x: 1,
            y: 1,
            w: 3,
            h: 2,
        };
        write_rect_at(&f, &c, 20, r).unwrap();
        let got = file_bytes(&f, 80);
        for (i, b) in got.iter().enumerate() {
            let (x, y) = ((i % 20) / 4, i / 20);
            let inside = (1..4).contains(&x) && (1..3).contains(&y);
            assert_eq!(*b, if inside { c[i] } else { 0 }, "byte {i} ({x}, {y})");
        }
    }

    #[test]
    fn a_rectangle_at_the_left_or_right_edge_moves_only_its_own_bytes() {
        let c = canvas(20, 4);
        for r in [
            Rect {
                x: 0,
                y: 1,
                w: 3,
                h: 2,
            },
            Rect {
                x: 2,
                y: 1,
                w: 3,
                h: 2,
            },
        ] {
            let f = tempfile::tempfile().unwrap();
            f.set_len(80).unwrap();
            write_rect_at(&f, &c, 20, r).unwrap();
            let got = file_bytes(&f, 80);
            for (i, b) in got.iter().enumerate() {
                let (x, y) = ((i % 20) as u32 / 4, i / 20);
                let inside = (r.x..r.x + r.w).contains(&x) && (1..3).contains(&y);
                assert_eq!(*b, if inside { c[i] } else { 0 }, "{r:?} byte {i}");
            }
        }
    }

    #[test]
    fn a_narrower_block_lands_row_by_row_at_its_place() {
        // a 5x4 screen (stride 20); a 3x2 block of stride 12 at (2, 1)
        let block: Vec<u8> = (100..124).collect();
        let f = tempfile::tempfile().unwrap();
        f.set_len(80).unwrap();
        write_block_at(&f, &block, 12, 20, rect(2, 1, 3, 2)).unwrap();
        let got = file_bytes(&f, 80);
        let mut want = vec![0u8; 80];
        want[28..40].copy_from_slice(&block[..12]);
        want[48..60].copy_from_slice(&block[12..]);
        assert_eq!(got, want);
        // only the first `to.w` pixels of a wider block row go out
        let f = tempfile::tempfile().unwrap();
        f.set_len(80).unwrap();
        write_block_at(&f, &block, 12, 20, rect(0, 2, 2, 2)).unwrap();
        let got = file_bytes(&f, 80);
        let mut want = vec![0u8; 80];
        want[40..48].copy_from_slice(&block[..8]);
        want[60..68].copy_from_slice(&block[12..20]);
        assert_eq!(got, want);
        // whole screen rows from a block with wider rows than the screen's: row by row
        let wide: Vec<u8> = (0..48).collect();
        let f = tempfile::tempfile().unwrap();
        f.set_len(80).unwrap();
        write_block_at(&f, &wide, 24, 20, rect(0, 1, 5, 2)).unwrap();
        let got = file_bytes(&f, 80);
        assert_eq!((&got[20..40], &got[40..60]), (&wide[..20], &wide[24..44]));
        // whole screen rows from a block laid out like the screen
        let rows: Vec<u8> = (0..40).collect();
        let f = tempfile::tempfile().unwrap();
        f.set_len(80).unwrap();
        write_block_at(&f, &rows, 20, 20, rect(0, 1, 5, 2)).unwrap();
        let got = file_bytes(&f, 80);
        assert_eq!(
            (&got[..20], &got[20..60], &got[60..]),
            (&[0u8; 20][..], &rows[..], &[0u8; 20][..])
        );
    }

    #[test]
    fn a_block_too_short_or_too_narrow_is_an_error() {
        let f = tempfile::tempfile().unwrap();
        let block = vec![1u8; 23];
        for (stride_b, r) in [
            (12, rect(0, 0, 3, 2)), // needs 24 bytes
            (8, rect(0, 0, 3, 1)),  // 12 bytes a row from rows of 8
            (12, rect(3, 0, 3, 1)), // past the screen's right edge
        ] {
            let e = write_block_at(&f, &block, stride_b, 20, r).unwrap_err();
            assert_eq!(e.kind(), std::io::ErrorKind::InvalidInput, "{r:?}");
        }
        // the last row needs only its own pixels, not a whole block row
        write_block_at(&f, &block[..20], 12, 20, rect(0, 0, 2, 2)).unwrap();
        // no rows: nothing to write, even from an empty block
        write_block_at(&f, &[], 12, 20, rect(1, 0, 3, 0)).unwrap();
        assert_eq!(f.metadata().unwrap().len(), 20 + 8);
    }

    #[test]
    fn a_rectangle_of_whole_rows_moves_those_rows() {
        let c = canvas(20, 4);
        let f = tempfile::tempfile().unwrap();
        f.set_len(80).unwrap();
        write_rect_at(
            &f,
            &c,
            20,
            Rect {
                x: 0,
                y: 2,
                w: 5,
                h: 2,
            },
        )
        .unwrap();
        let got = file_bytes(&f, 80);
        assert_eq!(&got[..40], &[0u8; 40][..]);
        assert_eq!(&got[40..], &c[40..]);
    }

    #[test]
    fn a_rectangle_outside_the_canvas_is_an_error() {
        let c = canvas(20, 4);
        let f = tempfile::tempfile().unwrap();
        for r in [
            Rect {
                x: 0,
                y: 3,
                w: 5,
                h: 2,
            },
            Rect {
                x: 2,
                y: 3,
                w: 3,
                h: 2,
            },
            Rect {
                x: 4,
                y: 3,
                w: 2,
                h: 1,
            },
            // past the right edge: it would spill into the next row
            Rect {
                x: 1,
                y: 0,
                w: 5,
                h: 1,
            },
            Rect {
                x: 6,
                y: 0,
                w: 0,
                h: 1,
            },
        ] {
            let e = write_rect_at(&f, &c, 20, r).unwrap_err();
            assert_eq!(e.kind(), std::io::ErrorKind::InvalidInput, "{r:?}");
        }
        // the empty rectangle writes nothing and is fine
        let empty = tempfile::tempfile().unwrap();
        write_rect_at(
            &empty,
            &c,
            20,
            Rect {
                x: 1,
                y: 1,
                w: 0,
                h: 0,
            },
        )
        .unwrap();
        write_rect_at(
            &empty,
            &c,
            20,
            Rect {
                x: 1,
                y: 1,
                w: 2,
                h: 0,
            },
        )
        .unwrap();
        assert_eq!(empty.metadata().unwrap().len(), 0);
    }
}
