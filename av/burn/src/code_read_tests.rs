use super::*;

#[test]
fn otsu_splits_a_bimodal_histogram_between_the_two_peaks() {
    // A clean black/white image: mass at 0 and 255. Otsu must cut between them.
    let mut hist = [0u64; 256];
    hist[20] = 1000; // dark cluster
    hist[230] = 1000; // light cluster
    let t = otsu_threshold(&hist);
    assert!(
        t > 20 && t < 230,
        "threshold between the two peaks, got {t}"
    );
}

#[test]
fn otsu_empty_histogram_is_neutral_midgray() {
    assert_eq!(otsu_threshold(&[0u64; 256]), 128);
}

#[test]
fn merge_payloads_keeps_each_distinct_identity_once() {
    // Pure de-dup contract: same (run_id, frame_id) collapses; a different frame_id (or
    // run_id) is a distinct mark and is kept.
    let a = Payload {
        run_id: 1,
        frame_id: 10,
        gen_ts_ns: 1,
    };
    let a_dup = Payload {
        run_id: 1,
        frame_id: 10,
        gen_ts_ns: 999, // same identity, different ts — still a duplicate
    };
    let b = Payload {
        run_id: 1,
        frame_id: 11,
        gen_ts_ns: 1,
    };
    let c = Payload {
        run_id: 2,
        frame_id: 10,
        gen_ts_ns: 1,
    };
    let mut into = vec![a];
    merge_payloads(&mut into, vec![a_dup, b, c]);
    assert_eq!(
        into.len(),
        3,
        "a_dup collapses onto a; b and c are new: {into:?}"
    );
    assert!(into.contains(&a) && into.contains(&b) && into.contains(&c));
}

fn code(frame_id: u32) -> Payload {
    Payload {
        run_id: 911_002,
        frame_id,
        gen_ts_ns: 1_718_600_000_000_000_000,
    }
}

/// A grey picture of `level` with the squares of `codes` at their places, each between the two
/// grey values given with it.
fn picture(level: u8, codes: &[(Payload, u32, u32, [u8; 2])]) -> GrayImage {
    let mut img = GrayImage::from_pixel(1280, 720, image::Luma([level]));
    for (payload, x0, y0, [dark, light]) in codes {
        let square = crate::code::render_payload_qr(payload, 320);
        for (x, y, p) in square.enumerate_pixels() {
            let v = if p.0[0] == 0 { *dark } else { *light };
            img.put_pixel(x0 + x, y0 + y, image::Luma([v]));
        }
    }
    img
}

const CRISP: [u8; 2] = [0, 255];

#[test]
fn every_code_of_a_picture_is_read_once_with_its_place() {
    let img = picture(90, &[(code(7), 100, 40, CRISP), (code(8), 800, 300, CRISP)]);
    let mut got = decode_qr_luma_all(img.clone());
    got.sort_by_key(|p| p.frame_id);
    assert_eq!(got, [code(7), code(8)]);
    // both passes read each: nothing is merged here. A place is right to about a module (7 px)
    let reads = decode_qr_luma_all_reads(img);
    assert_eq!(reads.len(), 4, "{reads:?}");
    for r in reads {
        let (x, y) = if r.payload == code(7) {
            (100.0, 40.0)
        } else {
            (800.0, 300.0)
        };
        let half = f64::from(crate::code::render_payload_qr(&r.payload, 320).width()) / 2.0;
        assert!((r.cx - x - half).abs() < 7.0, "{r:?}");
        assert!((r.cy - y - half).abs() < 7.0, "{r:?}");
    }
}

#[test]
fn a_picture_with_no_code_reads_nothing() {
    assert_eq!(decode_qr_luma_all(picture(90, &[])), []);
}

#[test]
fn a_read_of_a_crop_is_placed_in_its_frame() {
    let read = LocatedPayload {
        payload: code(1),
        cx: 10.0,
        cy: 20.0,
    };
    let at = read.in_frame(100, 200, 2.0, 0.5);
    assert_eq!((at.cx, at.cy, at.payload), (120.0, 210.0, code(1)));
}

#[test]
fn the_cut_is_the_middle_of_the_gap_between_the_two_peaks() {
    let mut hist = [0u64; 256];
    hist[20] = 1000;
    hist[230] = 500;
    assert_eq!(otsu_threshold(&hist), 124);
    let mut img = GrayImage::from_pixel(4, 1, image::Luma([20]));
    img.put_pixel(3, 0, image::Luma([230]));
    assert_eq!(binarize_otsu(&img).into_raw(), [0, 0, 0, 255]);
    // side by side there is no gap: the cut is the darker one, and at the cut it is white
    let mut img = GrayImage::from_pixel(2, 1, image::Luma([20]));
    img.put_pixel(1, 0, image::Luma([21]));
    assert_eq!(binarize_otsu(&img).into_raw(), [255, 255]);
}
