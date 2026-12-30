//! vstack#205: four pixels of a YUV row at once. Pixel by pixel through a table the camera's picture
//! took a third of a core on the cameras' processor, and autofocus got nothing of it.
//!
//! The numbers are those of [`crate::bt709`], so both give the same codes. The processor needs SSSE3;
//! without it nothing is converted here, and the caller goes on pixel by pixel.

use crate::{HALF, KBU, KGU, KGV, KRV, KY, SHIFT};

/// The bytes of one load.
const LOAD: usize = 16;
/// In a shuffle: a zero byte.
const ZERO: u8 = 0x80;

/// Where four pixels side by side read in a source row.
#[derive(Debug)]
pub(crate) struct Four {
    /// The first of the 16 bytes that hold all they need.
    pub at: usize,
    /// The shuffle that makes `Y 0 U 0` of each pixel, and the one for `Y 0 V 0`.
    pub yu: [u8; LOAD],
    pub yv: [u8; LOAD],
}

/// The fours of a row whose pixels have their pair at `groups[i].0` and their luma at `groups[i].1`;
/// U and V lie `u` and `u + 2` bytes into the pair. `need` is the length of the row. Empty when a
/// four does not fit in one load; pixels past the last whole four are in none.
pub(crate) fn fours(groups: &[(usize, usize)], u: usize, need: usize) -> Vec<Four> {
    let whole = groups.as_chunks::<4>().0.iter();
    let four = |px: &[(usize, usize); 4]| {
        // not past the end of the row
        let at = px[0].0.min(need.checked_sub(LOAD)?);
        let (mut yu, mut yv) = ([ZERO; LOAD], [ZERO; LOAD]);
        for (i, &(pair, luma)) in px.iter().enumerate() {
            let place = |byte: usize| {
                byte.checked_sub(at)
                    .filter(|b| (0..LOAD).contains(b))
                    .map(|b| b as u8)
            };
            (yu[i * 4], yu[i * 4 + 2]) = (place(luma)?, place(pair + u)?);
            (yv[i * 4], yv[i * 4 + 2]) = (place(luma)?, place(pair + u + 2)?);
        }
        Some(Four { at, yu, yv })
    };
    whole.map(four).collect::<Option<_>>().unwrap_or_default()
}

/// The pixels of `fours` from `line` into the first ones of `out`, as BGRA. Returns how many.
pub(crate) fn convert(fours: &[Four], line: &[u8], out: &mut [[u8; 4]]) -> usize {
    #[cfg(target_arch = "x86_64")]
    if is_x86_feature_detected!("ssse3") {
        // SAFETY: the processor has SSSE3.
        return unsafe { convert_ssse3(fours, line, out) };
    }
    0
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "ssse3")]
fn convert_ssse3(fours: &[Four], line: &[u8], out: &mut [[u8; 4]]) -> usize {
    use std::arch::x86_64::*;
    /// The 16 bytes as a vector.
    #[target_feature(enable = "sse2")]
    fn load(bytes: &[u8; LOAD]) -> __m128i {
        // SAFETY: 16 bytes to read, at any alignment.
        unsafe { _mm_loadu_si128(bytes.as_ptr().cast()) }
    }
    // factors for a pair of 16 bit numbers: the first is a pixel's Y, the second its U or V
    let pair =
        |y: i32, c: i32| _mm_unpacklo_epi16(_mm_set1_epi16(y as i16), _mm_set1_epi16(c as i16));
    // what the limited range's zeros (Y 16, U and V 128) and the rounding add
    let sum = |c: i32| _mm_set1_epi32(HALF - 16 * KY - 128 * c);
    let (y_rv, zero_r) = (pair(KY, KRV), sum(KRV));
    let (y_gu, only_gv, zero_g) = (pair(KY, KGU), pair(0, KGV), sum(KGU + KGV));
    // U's factor for blue is too large for 16 bits: half of it, twice
    let (y_bu, only_bu, zero_b) = (pair(KY, KBU / 2), pair(0, KBU / 2), sum(KBU));
    let opaque = _mm_set1_epi32(255);
    // from four B, four R, four G and four A to four pixels
    let pixels = _mm_setr_epi8(0, 8, 4, 12, 1, 9, 5, 13, 2, 10, 6, 14, 3, 11, 7, 15);
    let mut done = 0;
    for (four, px) in fours.iter().zip(out.as_chunks_mut::<4>().0) {
        let Some(bytes) = line.get(four.at..).and_then(|l| l.first_chunk()) else {
            break;
        };
        let src = load(bytes);
        let yu = _mm_shuffle_epi8(src, load(&four.yu));
        let yv = _mm_shuffle_epi8(src, load(&four.yv));
        let code = |a, zero| _mm_srai_epi32::<SHIFT>(_mm_add_epi32(a, zero));
        let b = _mm_add_epi32(_mm_madd_epi16(yu, y_bu), _mm_madd_epi16(yu, only_bu));
        let g = _mm_add_epi32(_mm_madd_epi16(yu, y_gu), _mm_madd_epi16(yv, only_gv));
        let r = _mm_madd_epi16(yv, y_rv);
        // packing clamps to a byte
        let br = _mm_packs_epi32(code(b, zero_b), code(r, zero_r));
        let ga = _mm_packs_epi32(code(g, zero_g), opaque);
        let bgra = _mm_shuffle_epi8(_mm_packus_epi16(br, ga), pixels);
        // SAFETY: `px` is 16 bytes to write, at any alignment.
        unsafe { _mm_storeu_si128(px.as_mut_ptr().cast(), bgra) };
        done += px.len();
    }
    done
}
