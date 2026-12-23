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

/// The cut by its definition: the middle of the cuts with the least spread inside the two sides.
/// Whole numbers, as a fraction over the product of the two sizes.
fn cut_by_definition(hist: &[u64; 256]) -> u8 {
    let side = |r: std::ops::RangeInclusive<usize>| {
        r.fold((0u128, 0u128, 0u128), |(n, s, q), v| {
            let (c, v) = (u128::from(hist[v]), v as u128);
            (n + c, s + c * v, q + c * v * v)
        })
    };
    // n * sum of squares - square of the sum = n^2 * the variance of one side
    let spread = |t: usize| {
        let ((n0, s0, q0), (n1, s1, q1)) = (side(0..=t), side(t + 1..=255));
        (n0 > 0 && n1 > 0).then(|| {
            ((n0 * q0 - s0 * s0) * n1 + (n1 * q1 - s1 * s1) * n0) as f64 / (n0 * n1) as f64
        })
    };
    let least = (0..255).filter_map(spread).fold(f64::MAX, f64::min);
    let best: Vec<usize> = (0..255)
        .filter(|&t| spread(t).is_some_and(|s| s <= least * (1.0 + 1e-12)))
        .collect();
    ((best[0] + best[best.len() - 1]) / 2) as u8
}

#[test]
fn the_cut_of_an_uneven_picture_is_the_one_by_definition() {
    let mut seed = 7u64;
    for round in 0..40 {
        let mut hist = [0u64; 256];
        for (v, h) in hist.iter_mut().enumerate() {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            let hill = if v < 40 + round { 9 } else { 1 + v as u64 / 60 };
            *h = 1 + (seed >> 40) % 50 * hill;
        }
        assert_eq!(
            otsu_threshold(&hist),
            cut_by_definition(&hist),
            "round {round}"
        );
    }
}

#[path = "code_read_rqrr_tests.rs"]
mod like_rqrr;

#[test]
fn only_the_known_assert_of_rqrr_is_kept_off_the_log() {
    static TOLD: AtomicU64 = AtomicU64::new(0);
    std::panic::set_hook(Box::new(|_| {
        TOLD.fetch_add(1, Ordering::Relaxed);
    }));
    // the hook is put over the one that is there, once
    decode_qr_luma_all(picture(90, &[]));
    let told = |f: fn()| {
        let before = TOLD.load(Ordering::Relaxed);
        assert!(std::panic::catch_unwind(f).is_err());
        TOLD.load(Ordering::Relaxed) - before
    };
    assert_eq!(told(like_rqrr::known_assert), 0);
    assert_eq!(told(like_rqrr::another), 1);
    assert_eq!(told(|| panic!("no scan >= 1 of rqrr's")), 1);
}
