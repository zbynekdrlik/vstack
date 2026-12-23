use super::*;
use crate::draw::{FOURCC_BGRA, FOURCC_BGRX};

const WAIT: Option<Duration> = Some(Duration::from_secs(20));

fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

/// Alone.
fn own() -> (Arc<Returns>, Arc<str>) {
    Default::default()
}

/// A screen that played until `t` and was then lost.
fn away(returns: &Arc<Returns>, key: &str, t: Instant) -> Comeback {
    let mut c = Comeback::default();
    let with = || (returns.clone(), key.into());
    assert_eq!(c.step(t, t, WAIT, || false), Step::Show, "a first start");
    assert!(!c.lost(t + LOST - ms(1), with));
    assert!(c.lost(t + LOST, with));
    assert!(!c.lost(t + LOST * 2, with), "said once");
    c
}

#[test]
fn a_short_gap_is_no_loss() {
    let t = Instant::now();
    let mut c = Comeback::default();
    assert!(!c.lost(t, own), "nothing came yet");
    for n in 0..5 {
        let at = t + (LOST - ms(1)) * n;
        assert!(!c.lost(at, own));
        assert_eq!(c.step(at, at, WAIT, || panic!("not looked at")), Step::Show);
    }
}

#[test]
fn the_first_good_picture_is_faded_in() {
    let t = Instant::now();
    let mut c = away(&Arc::default(), "A", t);
    let mut step = |at: u64, good| c.step(t + ms(at), t + ms(at + 40), WAIT, || good);
    assert_eq!(step(5_000, false), Step::LeaveOut);
    assert_eq!(step(24_999, false), Step::LeaveOut);
    assert_eq!(step(24_999, true), Step::Mix(0));
    // a black one in the fade is mixed as well
    assert_eq!(step(25_499, false), Step::Mix(128));
    assert_eq!(step(25_998, true), Step::Mix(255));
    assert_eq!(step(25_999, true), Step::Show);
    assert_eq!(step(26_000, false), Step::Show);
}

#[test]
fn a_source_that_stays_black_is_shown_after_the_wait() {
    let t = Instant::now();
    let mut c = away(&Arc::default(), "A", t);
    let mut step = |at: u64| c.step(t + ms(at), t + ms(at), WAIT, || false);
    assert_eq!(step(5_000), Step::LeaveOut);
    assert_eq!(step(24_999), Step::LeaveOut);
    assert_eq!(step(25_000), Step::Mix(0));
}

#[test]
fn without_a_wait_the_first_picture_is_shown() {
    let t = Instant::now();
    let mut c = away(&Arc::default(), "A", t);
    assert_eq!(c.step(t + ms(5_000), t, None, || false), Step::Show);
    assert_eq!(c.step(t + ms(5_016), t, WAIT, || false), Step::Show);
}

#[test]
fn a_second_loss_begins_anew() {
    let t = Instant::now();
    let mut c = away(&Arc::default(), "A", t);
    assert_eq!(
        c.step(t + ms(5_000), t + ms(5_000), WAIT, || true),
        Step::Mix(0)
    );
    assert_eq!(c.still(t + ms(6_000)), Some((Step::Mix(WHOLE), ms(0))));
    assert!(c.lost(t + ms(7_000), own));
    let t2 = t + ms(30_000);
    assert_eq!(c.step(t2, t2, WAIT, || false), Step::LeaveOut);
    assert_eq!(
        c.step(t2 + ms(500), t2 + ms(500), WAIT, || true),
        Step::Mix(0)
    );
}

#[test]
fn a_wall_fades_in_together() {
    let t = Instant::now();
    let wall = Arc::default();
    let (mut a, mut b) = (away(&wall, "A", t), away(&wall, "B", t));
    let step = |c: &mut Comeback, at: u64, good| c.step(t + ms(at), t + ms(at), WAIT, || good);
    // B has no picture yet
    assert_eq!(step(&mut a, 3_000, true), Step::LeaveOut);
    assert_eq!(step(&mut a, 4_000, true), Step::LeaveOut);
    // B is black by design: A's picture is enough for both
    assert_eq!(step(&mut b, 4_000, false), Step::Mix(0));
    for (at, share) in [(4_250, 64), (4_500, 128)] {
        assert_eq!(step(&mut a, at, true), Step::Mix(share));
        assert_eq!(step(&mut b, at, false), Step::Mix(share));
    }
    assert_eq!(step(&mut a, 5_000, true), Step::Show);
    assert_eq!(step(&mut b, 5_000, false), Step::Show);
}

#[test]
fn an_output_that_stays_away_holds_the_wall_no_longer_than_the_wait() {
    let t = Instant::now();
    let wall = Arc::default();
    let (mut a, b) = (away(&wall, "A", t), away(&wall, "B", t));
    let step = |c: &mut Comeback, at: u64| c.step(t + ms(at), t + ms(at), WAIT, || true);
    assert_eq!(step(&mut a, 3_000), Step::LeaveOut);
    assert_eq!(step(&mut a, 22_999), Step::LeaveOut);
    assert_eq!(step(&mut a, 23_000), Step::Mix(0));
    // one that is switched off is waited for no more
    let mut a = away(&wall, "A", t);
    assert_eq!(step(&mut a, 3_000), Step::LeaveOut);
    drop(b);
    assert_eq!(step(&mut a, 3_016), Step::Mix(0));
}

/// 64 x 64 of one colour, with `spots` pixels in `other`.
fn black(fourcc: u32, px: [u8; 4], other: [u8; 4], spots: usize) -> bool {
    let bpp = if fourcc == FOURCC_UYVY { 2 } else { 4 };
    let stride = 64 * bpp + 12;
    let mut data = vec![255; stride * 64];
    for row in data.chunks_mut(stride) {
        for p in row[..64 * bpp].chunks_mut(4) {
            p.copy_from_slice(&px);
        }
    }
    for p in data.chunks_mut(4).take(spots) {
        p.copy_from_slice(&other);
    }
    let pic = Picture {
        data: &data,
        width: 64,
        height: 64,
        stride,
    };
    is_black(fourcc, pic)
}

#[test]
fn black_is_told_from_a_picture() {
    // limited range black, with noise; a full blue is as dark, but no black
    assert!(black(FOURCC_UYVY, [128, 16, 128, 16], [0; 4], 0));
    assert!(black(FOURCC_UYVY, [160, 32, 96, 32], [0; 4], 0));
    assert!(!black(FOURCC_UYVY, [161, 16, 128, 16], [0; 4], 0));
    assert!(!black(FOURCC_UYVY, [128, 16, 95, 16], [0; 4], 0));
    assert!(!black(FOURCC_UYVY, [128, 33, 128, 33], [0; 4], 0));
    for f in [FOURCC_BGRX, FOURCC_BGRA] {
        // its alpha does not count
        assert!(black(f, [32, 32, 32, 255], [0; 4], 0));
        for px in [[33, 0, 0, 0], [0, 33, 0, 0], [0, 0, 33, 0]] {
            assert!(!black(f, px, [0; 4], 0));
        }
    }
    // a picture on a part of it
    assert!(!black(FOURCC_BGRX, [0; 4], [200; 4], 64));
}

#[test]
fn a_mix_goes_from_the_kept_picture_to_the_live_one() {
    let (kept, live) = ([0, 255, 100, 16], [255, 0, 200, 16]);
    let of = |share| {
        let mut out = [7; 4];
        mix(&kept, &live, share, &mut out);
        out
    };
    assert_eq!(of(0), kept);
    assert_eq!(of(WHOLE), live);
    assert_eq!(of(300), live);
    assert_eq!(of(64), [63, 191, 125, 16]);
}

#[test]
fn only_the_asked_rows_are_mixed() {
    let of = |kept: usize, live: usize, rows| {
        let mut dst = [7u8; 32];
        let fade = Fade {
            kept: vec![100; kept],
            live: vec![200; live],
            share: 128,
        };
        let ok = mix_rows(&fade, &mut dst, 16, rows);
        (ok, dst[0], dst[15], dst[16], dst[31])
    };
    assert_eq!(of(32, 32, 0..2), (true, 150, 150, 150, 150));
    assert_eq!(of(32, 32, 0..1), (true, 150, 150, 7, 7));
    assert_eq!(of(32, 32, 1..2), (true, 7, 7, 150, 150));
    // none kept, or one of another size: the live one as it is
    assert_eq!(of(0, 32, 0..2), (true, 200, 200, 200, 200));
    assert_eq!(of(32, 0, 0..2), (false, 7, 7, 7, 7));
}

#[test]
fn a_still_goes_on_by_the_clock() {
    let t = Instant::now();
    let mut c = away(&Arc::default(), "A", t);
    assert_eq!(c.pause(), ms(200));
    assert_eq!(c.still(t + ms(4_000)), None, "nothing came yet");
    assert_eq!(
        c.step(t + ms(5_000), t + ms(5_050), WAIT, || true),
        Step::Mix(0)
    );
    assert_eq!(c.pause(), STILL_STEP);
    assert_eq!(c.still(t + ms(5_099)), None, "the next one may still come");
    assert_eq!(c.still(t + ms(5_100)), Some((Step::Mix(25), ms(50))));
    assert_eq!(c.still(t + ms(5_500)), Some((Step::Mix(128), ms(50))));
    assert_eq!(c.still(t + ms(6_000)), Some((Step::Mix(WHOLE), ms(50))));
    assert_eq!(c.still(t + ms(6_040)), None, "it is done");
    assert_eq!(c.pause(), ms(200));
}

#[test]
fn a_good_picture_that_waits_for_its_wall_is_not_given_up() {
    let t = Instant::now();
    let wall = Arc::default();
    let (mut a, mut b) = (away(&wall, "A", t), away(&wall, "B", t));
    assert_eq!(
        a.step(t + ms(3_000), t + ms(3_000), WAIT, || true),
        Step::LeaveOut
    );
    assert!(!a.lost(t + ms(9_000), own));
    assert_eq!(a.still(t + ms(22_999)), None);
    assert_eq!(a.still(t + ms(23_000)), Some((Step::Mix(0), ms(0))));
    // a black one is: the source went away again
    assert_eq!(
        b.step(t + ms(30_000), t + ms(30_000), WAIT, || false),
        Step::LeaveOut
    );
    assert!(b.lost(t + ms(32_000), own));
}

#[test]
fn a_screen_seen_to_be_lost_a_little_later_goes_with_the_others() {
    let t = Instant::now();
    let wall = Arc::default();
    let mut a = away(&wall, "A", t);
    assert_eq!(
        a.step(t + ms(3_000), t + ms(3_000), WAIT, || true),
        Step::Mix(0)
    );
    let mut b = away(&wall, "B", t);
    let mut step = |at: u64| b.step(t + ms(at), t + ms(at), WAIT, || false);
    assert_eq!(step(3_250), Step::Mix(64));
    assert_eq!(step(4_000), Step::Show);
    // one that comes back a second later has its own way
    let mut b = away(&wall, "B", t);
    assert_eq!(
        b.step(t + ms(4_000), t + ms(4_000), WAIT, || false),
        Step::LeaveOut
    );
}

#[test]
fn the_log_hears_of_the_wait_and_of_its_end_once() {
    let mut c = Comeback::default();
    assert_eq!(c.news(Step::Show), None);
    let wait = Some("waiting for a picture that is not black");
    assert_eq!(c.news(Step::LeaveOut), wait);
    assert_eq!(c.news(Step::LeaveOut), None);
    assert_eq!(c.news(Step::Mix(0)), Some("its picture is shown"));
    assert_eq!(c.news(Step::Show), None);
}

/// Which pixels are looked at, and how many bright ones make a picture.
#[test]
fn one_bright_pixel_in_five_hundred_is_a_picture() {
    let bright = |width: usize, height: usize, bpp: usize, at: &dyn Fn(usize, usize) -> bool| {
        let mut data = vec![0; width * bpp * height];
        for (n, p) in data.chunks_mut(4).enumerate() {
            let row = width * bpp / 4;
            let on = at(n / row, n % row);
            match (bpp, on) {
                (2, _) => p.copy_from_slice(&[128, if on { 200 } else { 16 }, 128, 16]),
                (_, true) => p.fill(200),
                _ => {}
            }
        }
        let (fourcc, stride) = (
            if bpp == 2 { FOURCC_UYVY } else { FOURCC_BGRX },
            width * bpp,
        );
        !is_black(
            fourcc,
            Picture {
                data: &data,
                width,
                height,
                stride,
            },
        )
    };
    // 16 pixels a row, every 8th row: one looked at in each
    for bpp in [2, 4] {
        assert!(bright(16, 8 * 500, bpp, &|y, x| (y, x) == (8, 0)));
        assert!(!bright(16, 8 * 501, bpp, &|y, x| (y, x) == (8, 0)));
        // every 16th pixel: 8 pairs of UYVY
        let step = 4 * bpp;
        assert!(!bright(256, 8, bpp, &|_, x| x % step != 0));
        assert!(bright(256, 8, bpp, &|_, x| x % (4 * step) == step));
        // to the row's end
        assert!(bright(256, 8, bpp, &|_, x| x == 256 * bpp / 4 - step));
    }
}
