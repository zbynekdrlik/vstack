//! The colours of a picture as NDI sends them. The shader of `live` does the same.

use crate::line::Form;

/// How much of each difference is in red, green and blue: BT.709.
const RED: f32 = 1.5748;
const GREEN: [f32; 2] = [-0.187_324, -0.468_124];
const BLUE: f32 = 1.8556;

/// A pair of points, U Y V Y, as two of RGBA. Both have the same difference, as the libraries do it too.
fn pair([u, first, v, second]: [u8; 4]) -> [[u8; 4]; 2] {
    let [blue, red] = [u, v].map(|of| (f32::from(of) - 128.0) / 224.0);
    [first, second].map(|light| {
        let light = (f32::from(light) - 16.0) / 219.0;
        let green = light + GREEN[0] * blue + GREEN[1] * red;
        let colour = [light + RED * red, green, light + BLUE * blue];
        // It ends at 0 and 255 by itself.
        let [red, green, blue] = colour.map(|of| (of * 255.0).round() as u8);
        [red, green, blue, 255]
    })
}

/// Writes a row of `to` points, four bytes each, from the row as it came and the one that says how much
/// each point covers, if there is such.
pub fn row(form: Form, from: &[u8], alpha: Option<&[u8]>, to: &mut [u8]) {
    let to = to.as_chunks_mut::<4>().0;
    let from = from.as_chunks::<4>().0;
    match form {
        Form::Uyvy | Form::Uyva => {
            for (to, from) in to.chunks_mut(2).zip(from) {
                to.copy_from_slice(&pair(*from)[..to.len()]);
            }
        }
        Form::Rgba | Form::Rgbx => to.copy_from_slice(from),
        Form::Bgra | Form::Bgrx => {
            for (to, [blue, green, red, alpha]) in to.iter_mut().zip(from) {
                *to = [*red, *green, *blue, *alpha];
            }
        }
    }
    if let Some(alpha) = alpha {
        for (to, alpha) in to.iter_mut().zip(alpha) {
            to[3] = *alpha;
        }
    }
    if !form.has_alpha() {
        for to in to {
            to[3] = 255;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What nstack 0.7.5 made of these colours, from RGB to UYVY (measured on 1.1.2027).
    #[test]
    fn the_colours_of_a_pair_are_those_that_were_sent() {
        for (sent, came) in [
            ([255, 0, 0], [102, 63, 240]),
            ([0, 255, 0], [42, 173, 26]),
            ([0, 0, 255], [240, 32, 118]),
            ([255, 255, 255], [128, 235, 128]),
            ([0, 0, 0], [128, 16, 128]),
            ([128, 128, 128], [128, 126, 128]),
            ([255, 255, 0], [16, 219, 138]),
            ([200, 100, 50], [96, 117, 174]),
        ] {
            let [u, light, v] = came;
            let two = pair([u, light, v, light]);
            assert_eq!(two[0], two[1]);
            for (got, sent) in two[0].into_iter().zip(sent) {
                assert!(got.abs_diff(sent) <= 2, "{came:?}: {two:?} for {sent}");
            }
            assert_eq!(two[0][3], 255);
        }
    }

    #[test]
    fn each_point_of_a_pair_has_its_own_light() {
        assert_eq!(pair([128, 16, 128, 235]), [[0, 0, 0, 255], [255; 4]]);
        // Brighter than white and darker than black end there.
        assert_eq!(pair([128, 255, 128, 0]), [[255; 4], [0, 0, 0, 255]]);
    }

    #[test]
    fn a_row_keeps_its_order_and_what_it_covers() {
        let four = [1, 2, 3, 4, 5, 6, 7, 8];
        let clear = [9, 10];
        let mut to = [0; 8];
        for (form, alpha, expected) in [
            (Form::Rgba, None, [1, 2, 3, 4, 5, 6, 7, 8]),
            (Form::Rgbx, None, [1, 2, 3, 255, 5, 6, 7, 255]),
            (Form::Bgra, None, [3, 2, 1, 4, 7, 6, 5, 8]),
            (Form::Bgrx, None, [3, 2, 1, 255, 7, 6, 5, 255]),
        ] {
            row(form, &four, alpha, &mut to);
            assert_eq!(to, expected, "{form:?}");
        }
        let grey = [128, 16, 128, 235];
        row(Form::Uyvy, &grey, None, &mut to);
        assert_eq!(to, [0, 0, 0, 255, 255, 255, 255, 255]);
        row(Form::Uyva, &grey, Some(&clear), &mut to);
        assert_eq!(to, [0, 0, 0, 9, 255, 255, 255, 10]);
    }
}
