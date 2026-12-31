//! A picture from memory, and how Spout wants it.

#[cfg(any(windows, test))]
use crate::SpoutError;

/// RGBA, 8 bits, the colour not multiplied by the alpha.
#[derive(Debug, Clone, Copy)]
pub struct Picture<'a> {
    pub width: u32,
    pub height: u32,
    /// Bytes from the start of one row to the next.
    pub stride: usize,
    pub rgba: &'a [u8],
}

#[cfg(any(windows, test))]
impl<'a> Picture<'a> {
    /// Its rows, without what is between them.
    pub(crate) fn rows(self) -> Result<impl Iterator<Item = &'a [u8]>, SpoutError> {
        let (width, height) = (self.width as usize, self.height as usize);
        let (row, stride, rgba) = (width * 4, self.stride, self.rgba);
        // The last row may end where its points end.
        let all = stride.saturating_mul(height);
        let there = rgba.len() >= all.saturating_sub(stride.saturating_sub(row));
        if row == 0 || height == 0 || stride < row || !there {
            let is = rgba.len();
            return Err(SpoutError::Picture(format!(
                "{width} × {height}, {stride} bytes a row, {is} bytes in all"
            )));
        }
        Ok(rgba
            .chunks(stride)
            .take(height)
            .map(move |line| &line[..row]))
    }
}

/// Whether a texture is a single picture: `of` is how many sizes, layers and samples a point it has.
/// The card copies nothing else into the one for the receivers, and says nothing about it.
#[cfg(any(windows, test))]
pub(crate) fn one(of: [u32; 3]) -> Result<(), SpoutError> {
    let [sizes, layers, samples] = of;
    match of {
        [1, 1, 1] => Ok(()),
        _ => Err(SpoutError::Picture(format!(
            "a texture with {sizes} sizes, {layers} layers and {samples} samples a point"
        ))),
    }
}

/// Writes one row as Spout has it: BGRA, the colour multiplied by the alpha. Resolume takes it for
/// that; a colour that is not multiplied would shine at the soft edges of letters.
#[cfg(any(windows, test))]
pub(crate) fn write(row: &[u8], to: &mut [u8]) {
    for (from, to) in row.as_chunks().0.iter().zip(to.as_chunks_mut().0) {
        let point = u32::from_le_bytes(*from);
        let alpha = point >> 24;
        let red_and_blue = times(point, alpha);
        let green = times(point >> 8, alpha) & 0xFF;
        *to = (red_and_blue.rotate_left(16) + (green << 8) + (alpha << 24)).to_le_bytes();
    }
}

/// `value * alpha / 255`, rounded, for the two values in the first and the third byte. Neither
/// leaves its 16 bits, and the processor does several points at once: three times as fast as one
/// value after another.
#[cfg(any(windows, test))]
fn times(two: u32, alpha: u32) -> u32 {
    const TWO: u32 = 0x00FF_00FF;
    let product = (two & TWO) * alpha + 0x0080_0080;
    ((product + (product >> 8 & TWO)) >> 8) & TWO
}

#[cfg(test)]
mod tests {
    use super::*;

    fn picture(width: u32, height: u32, stride: usize, rgba: &[u8]) -> Picture<'_> {
        Picture {
            width,
            height,
            stride,
            rgba,
        }
    }

    #[test]
    fn every_colour_is_multiplied_by_every_alpha_and_rounded() {
        for value in 0..=255 {
            for alpha in 0..=255 {
                let exact = (f64::from(value) * f64::from(alpha) / 255.0).round() as u8;
                let mut out = [0; 4];
                // The other colours are as large as they can be, and must not run over into it.
                for place in 0..3 {
                    let mut point = [255, 255, 255, alpha];
                    point[place] = value;
                    write(&point, &mut out);
                    let mut expected = [alpha; 4];
                    expected[2 - place] = exact;
                    assert_eq!(out, expected, "{point:?}");
                }
            }
        }
    }

    #[test]
    fn red_and_blue_change_places_and_the_alpha_stays() {
        let row = [10, 20, 30, 255, 200, 100, 50, 51, 255, 255, 255, 0];
        let mut out = [9; 12];
        write(&row, &mut out);
        assert_eq!(out, [30, 20, 10, 255, 10, 20, 40, 51, 0, 0, 0, 0]);
    }

    #[test]
    fn a_row_ends_where_its_points_end() {
        // Two rows of one point, with four bytes between them.
        let rgba: Vec<u8> = (0..16).collect();
        let rows = |rgba: &[u8]| -> Vec<Vec<u8>> {
            let rows = picture(1, 2, 8, rgba).rows().unwrap();
            rows.map(<[u8]>::to_vec).collect()
        };
        assert_eq!(rows(&rgba), [[0, 1, 2, 3], [8, 9, 10, 11]]);
        assert_eq!(rows(&rgba[..12]), [[0, 1, 2, 3], [8, 9, 10, 11]]);
        // The usual picture has nothing between its rows.
        let all: Vec<&[u8]> = picture(2, 2, 8, &rgba).rows().unwrap().collect();
        assert_eq!(all, [&rgba[..8], &rgba[8..]]);
    }

    #[test]
    fn a_texture_is_one_picture_and_no_more() {
        assert_eq!(one([1, 1, 1]), Ok(()));
        for other in [[2, 1, 1], [0, 1, 1], [1, 6, 1], [1, 1, 4]] {
            let error = one(other).unwrap_err();
            assert!(error.is_one_picture(), "{error}");
        }
    }

    #[test]
    fn what_is_no_whole_picture_is_refused() {
        let rgba = [0; 16];
        for wrong in [
            picture(0, 2, 8, &rgba),
            picture(1, 0, 8, &rgba),
            picture(2, 2, 4, &rgba),
            picture(1, 2, 8, &rgba[..11]),
            picture(2, 3, 8, &rgba),
            picture(1, 1, 0, &rgba),
            picture(1, 3, usize::MAX / 2, &rgba),
        ] {
            let error = wrong.rows().err().unwrap();
            assert!(error.is_one_picture(), "{error}");
            let size = format!("{} × {}, ", wrong.width, wrong.height);
            assert!(error.to_string().contains(&size), "{error}");
        }
    }
}
