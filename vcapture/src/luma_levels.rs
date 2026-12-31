//! Issue 1430: raw luma levels of the captured YUYV frame.
//!
//! The PP cameras (BMPCC -> Cam Link 4K -> cambox) need about twice the ISO for a normal picture.
//! The lead hypothesis is a video-range mismatch: a grabber that delivers FULL-range YUV (0-255)
//! while every receiver reads it as limited (16-235). Nothing measured the raw grabber levels:
//! `capture::mean_chroma` reads only U/V and `capture::luma_roughness` only |Y0 - Y1|. This module
//! reads the luma bytes themselves and reports the share outside the limited range plus p1 / p99.
//! A full-range source on a normal scene shows a real share below 16 / above 235; a limited one
//! shows about 0. Std-only, so the tests run without the probe feature.

/// Every Nth macropixel of a row is sampled, one further to the right in each row (vstack#211).
const LUMA_SAMPLE_STRIDE: usize = 64;

/// The lowest luma code of the limited ("video") range.
pub const LIMITED_RANGE_BLACK: u8 = 16;

/// The highest luma code of the limited ("video") range.
pub const LIMITED_RANGE_WHITE: u8 = 235;

/// Issue 1592: a picture whose 99th luma percentile sits BELOW this code is black. Video black is
/// [`LIMITED_RANGE_BLACK`] (16), a full-range black 0, and the grabber's no-signal fill read
/// `p1=0 p99=0` in every black window of the 12.12.2026 concert (cam1, cam3, cam4); the 8 codes
/// above video black take a black picture's noise. A lit picture has its brightest 1 % far above.
pub const BLACK_P99_BAR: u8 = 24;

const _: () = assert!(BLACK_P99_BAR > LIMITED_RANGE_BLACK);

/// Whether a sampled picture with this 99th luma percentile is black ([`BLACK_P99_BAR`]).
pub fn is_black(p99: u8) -> bool {
    p99 < BLACK_P99_BAR
}

/// Whether a picture with this 99th luma percentile is the card's own, sent while the camera gives
/// no signal (vstack#185). The SNV cards send every pixel at 0, the Cam Link 4K a small white text
/// on 0 (cam1, cam4, cam6, cam7 on 28.12.2026: 99.6 % of the samples at 0). A camera's black is 16
/// on a limited-range path, so [`is_black`] takes a dark scene too and this one does not. In the 1
/// to 4 s at each end of an outage the SNV cards send a flat 16, which stays a picture here.
pub fn is_no_signal(p99: u8) -> bool {
    p99 == 0
}

/// Whether the camera gives a picture, as the sampled pictures tell it (vstack#185).
#[derive(Debug, Default)]
pub struct CameraSignal(Option<bool>);

impl CameraSignal {
    /// `None` = no picture could be sampled (none yet, or a format without luma samples).
    pub fn known(&self) -> Option<bool> {
        self.0
    }

    /// The next sampled picture's levels. Returns what to log when the signal came or went.
    pub fn sampled(&mut self, levels: Option<LumaLevels>) -> Option<&'static str> {
        let now = levels.map(|l| !is_no_signal(l.p99));
        if std::mem::replace(&mut self.0, now) == now {
            return None;
        }
        now.map(|signal| match signal {
            true => "the camera gives a picture",
            false => "no signal from the camera: the card sends its own black picture",
        })
    }
}

/// The luma levels of one sampled frame.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LumaLevels {
    /// The 1st percentile of the sampled luma codes.
    pub p1: u8,
    /// The 99th percentile of the sampled luma codes.
    pub p99: u8,
    /// Percent of the sampled luma codes below [`LIMITED_RANGE_BLACK`].
    pub below_black_pct: f32,
    /// Percent of the sampled luma codes above [`LIMITED_RANGE_WHITE`].
    pub above_white_pct: f32,
    /// How many luma codes were sampled.
    pub samples: u64,
}

impl LumaLevels {
    /// The `capture luma:` log text.
    pub fn describe(&self) -> String {
        format!(
            "p1={} p99={} below16={:.1}% above235={:.1}% samples={}",
            self.p1, self.p99, self.below_black_pct, self.above_white_pct, self.samples
        )
    }
}

/// The luma levels of a YUYV422 frame (`Y0 U Y1 V` per 4-byte macropixel).
///
/// Honours `stride` (bytes per row) so a row-padded device is sampled on real pixels only, samples
/// every [`LUMA_SAMPLE_STRIDE`] macropixels of each row and reads both luma bytes of a sampled
/// macropixel. A macropixel whose bytes fall outside the buffer is skipped. `None` when nothing
/// was sampled (zero dimensions or an undersized buffer).
///
/// The first column moves on with every row, so a column counts by what it covers of the picture.
/// With the same columns in every row, the first at the left edge, a white line there was 3.3 % of
/// the samples of a black picture. It covers 0.05 % of it, and the picture counted as lit
/// (vstack#211).
pub fn luma_levels(frame: &[u8], width: usize, height: usize, stride: usize) -> Option<LumaLevels> {
    let macropixels_per_row = width / 2;
    if macropixels_per_row == 0 || height == 0 {
        return None;
    }
    let step = LUMA_SAMPLE_STRIDE.min(macropixels_per_row);
    let mut hist = [0u64; 256];
    let mut samples: u64 = 0;
    for y in 0..height {
        let row_start = y * stride;
        for mp in (y % step..macropixels_per_row).step_by(step) {
            let idx = row_start + mp * 4;
            if idx + 3 < frame.len() {
                hist[frame[idx] as usize] += 1;
                hist[frame[idx + 2] as usize] += 1;
                samples += 2;
            }
        }
    }
    if samples == 0 {
        return None;
    }
    let below: u64 = hist[..LIMITED_RANGE_BLACK as usize].iter().sum();
    let above: u64 = hist[LIMITED_RANGE_WHITE as usize + 1..].iter().sum();
    Some(LumaLevels {
        p1: percentile(&hist, samples, 1),
        p99: percentile(&hist, samples, 99),
        below_black_pct: below as f32 * 100.0 / samples as f32,
        above_white_pct: above as f32 * 100.0 / samples as f32,
        samples,
    })
}

/// The smallest code whose cumulative count reaches `pct` percent of `total` (nearest rank).
fn percentile(hist: &[u64; 256], total: u64, pct: u64) -> u8 {
    let rank = (total * pct).div_ceil(100).max(1);
    let mut cum = 0u64;
    for (code, n) in hist.iter().enumerate() {
        cum += n;
        if cum >= rank {
            return code as u8;
        }
    }
    255
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A tightly packed YUYV frame whose luma walks `lo..=hi` row by row (every pixel of row `y` is
    /// `lo + y % span`), chroma neutral, so the subsampled pixels of each row share one code.
    fn ramp(width: usize, height: usize, lo: u8, hi: u8) -> Vec<u8> {
        let mut f = vec![128u8; width * 2 * height];
        let span = (hi - lo) as usize + 1;
        for (y, row) in f.chunks_exact_mut(width * 2).enumerate() {
            for luma in row.iter_mut().step_by(2) {
                *luma = lo + (y % span) as u8;
            }
        }
        f
    }

    #[test]
    fn a_limited_range_picture_has_nothing_outside_16_to_235() {
        let f = ramp(1920, 1080, 16, 235);
        let l = luma_levels(&f, 1920, 1080, 1920 * 2).expect("sampled");
        assert_eq!(l.below_black_pct, 0.0);
        assert_eq!(l.above_white_pct, 0.0);
        assert!(l.p1 >= 16 && l.p99 <= 235, "{l:?}");
    }

    #[test]
    fn a_full_range_picture_shows_its_share_below_16_and_above_235() {
        let f = ramp(1920, 1024, 0, 255); // 4 whole cycles of the 256 codes
        let l = luma_levels(&f, 1920, 1024, 1920 * 2).expect("sampled");
        // 16 of 256 codes below 16 (6.25 %), 20 of 256 above 235 (7.8 %) on a uniform ramp.
        assert!((l.below_black_pct - 6.25).abs() < 1.0, "{l:?}");
        assert!((l.above_white_pct - 7.81).abs() < 1.0, "{l:?}");
        assert!(l.p1 < 16 && l.p99 > 235, "{l:?}");
    }

    /// The two no-signal pictures of our cards, and what is none: a camera in the dark, the flat
    /// video black at the ends of an outage, a picture.
    #[test]
    fn the_cards_own_picture_is_no_signal_and_a_dark_scene_is_one() {
        let (w, h) = (1920usize, 1080usize);
        let no_signal = |f: &[u8]| is_no_signal(luma_levels(f, w, h, w * 2).expect("sampled").p99);
        let flat = |luma: u8| {
            let mut f = vec![127u8; w * 2 * h];
            f.iter_mut().step_by(2).for_each(|y| *y = luma);
            f
        };
        assert!(no_signal(&flat(0)), "the SNV card");
        let mut text = flat(0);
        // a white text over 4 of 1080 rows: 0.4 % of the picture
        text[w * 2 * 500..w * 2 * 504]
            .iter_mut()
            .step_by(2)
            .for_each(|y| *y = 255);
        assert!(no_signal(&text), "the Cam Link 4K");
        assert!(!no_signal(&flat(1)));
        assert!(!no_signal(&flat(16)), "video black");
        assert!(
            !no_signal(&ramp(w, h, 14, 18)),
            "a camera with its lens covered"
        );
        assert!(!no_signal(&ramp(w, h, 16, 235)));
    }

    /// The picture of cam2, cam3 and cam5 on 31.12.2026: one luma everywhere, and on both sides a
    /// white line with a black one beside it (vstack#211).
    fn with_lines_at_the_edges(w: usize, h: usize, luma: u8) -> Vec<u8> {
        let mut f = vec![128u8; w * 2 * h];
        for row in f.chunks_exact_mut(w * 2) {
            row.iter_mut().step_by(2).for_each(|y| *y = luma);
            for (x, line) in [(0, 255), (1, 0), (w - 2, 0), (w - 1, 255)] {
                row[x * 2] = line;
            }
        }
        f
    }

    #[test]
    fn a_black_picture_with_a_line_at_each_edge_is_black() {
        let levels = |luma: u8| {
            let f = with_lines_at_the_edges(1920, 1080, luma);
            luma_levels(&f, 1920, 1080, 1920 * 2).expect("sampled")
        };
        let black = levels(16);
        assert_eq!((black.p1, black.p99), (16, 16), "{black:?}");
        assert!(is_black(black.p99) && !is_no_signal(black.p99));
        let no_signal = levels(0);
        assert!(is_no_signal(no_signal.p99), "{no_signal:?}");
        assert!(!is_black(levels(90).p99));
    }

    /// Every column counts by what it covers, wherever a line stands: over 64 rows each of the 960
    /// macropixels of a row is read once.
    #[test]
    fn an_upright_line_counts_by_its_width_in_every_place() {
        let (w, h) = (1920usize, 64usize);
        let mut f = vec![16u8; w * 2 * h];
        let mut line = |mp: usize, luma: u8| {
            for row in f.chunks_exact_mut(w * 2) {
                row[mp * 4] = luma;
                row[mp * 4 + 2] = luma;
            }
            luma_levels(&f, w, h, w * 2).expect("sampled")
        };
        for mp in 0..w / 2 {
            let l = line(mp, 255);
            assert_eq!((l.p99, l.samples), (16, 1920), "{mp}");
            assert_eq!(l.above_white_pct, 100.0 / 960.0, "{mp}");
            line(mp, 16);
        }
    }

    /// A row shorter than the step gives one macropixel, also below the row where the step ends,
    /// and it is not always the first.
    #[test]
    fn a_narrow_picture_is_sampled_in_every_row() {
        let f = with_lines_at_the_edges(64, 128, 16);
        let l = luma_levels(&f, 64, 128, 128).expect("sampled");
        assert_eq!(l.samples, 256);
        assert_eq!(l.above_white_pct, 100.0 * 2.0 / 64.0, "{l:?}");
    }

    #[test]
    fn the_signal_is_told_when_it_comes_and_goes() {
        let levels = |p99: u8| {
            let f: Vec<u8> = (0..64 * 32).flat_map(|_| [p99, 128]).collect();
            luma_levels(&f, 64, 32, 128)
        };
        let mut s = CameraSignal::default();
        assert_eq!((s.sampled(None), s.known()), (None, None));
        assert!(s.sampled(levels(90)).unwrap().contains("gives a picture"));
        assert_eq!(s.known(), Some(true));
        assert_eq!((s.sampled(levels(16)), s.known()), (None, Some(true)));
        assert!(s.sampled(levels(0)).unwrap().contains("no signal"));
        assert_eq!((s.sampled(levels(0)), s.known()), (None, Some(false)));
        assert!(s.sampled(levels(90)).is_some());
        assert_eq!((s.sampled(None), s.known()), (None, None));
    }

    #[test]
    fn row_padding_is_never_sampled() {
        let (w, h, stride) = (128usize, 4usize, 128 * 2 + 64);
        let mut f = vec![0u8; stride * h]; // padding = 0, a code below 16
        for y in 0..h {
            for x in 0..w * 2 {
                f[y * stride + x] = if x % 2 == 0 { 100 } else { 128 };
            }
        }
        let l = luma_levels(&f, w, h, stride).expect("sampled");
        assert_eq!(l.below_black_pct, 0.0, "{l:?}");
        assert_eq!((l.p1, l.p99), (100, 100));
    }

    #[test]
    fn an_empty_or_undersized_frame_reads_nothing() {
        assert_eq!(luma_levels(&[], 1920, 1080, 3840), None);
        assert_eq!(luma_levels(&[16, 128, 16], 2, 1, 4), None);
        assert_eq!(luma_levels(&[16, 128, 16, 128], 0, 1, 4), None);
    }

    #[test]
    fn the_log_text_names_every_term() {
        let l = LumaLevels {
            p1: 4,
            p99: 250,
            below_black_pct: 3.25,
            above_white_pct: 1.5,
            samples: 32400,
        };
        assert_eq!(
            l.describe(),
            "p1=4 p99=250 below16=3.2% above235=1.5% samples=32400"
        );
    }
}
