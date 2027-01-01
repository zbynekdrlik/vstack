//! A picture as a file.

use std::io::Write;

/// A finished picture without padding: RGBA, 8 bits, sRGB, straight alpha.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Still {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

impl Still {
    /// The pixel in column `x` and row `y`, counted from the top left corner. It has to lie inside.
    #[track_caller]
    pub fn pixel(&self, x: u32, y: u32) -> [u8; 4] {
        assert!(x < self.width, "column {x} of {}", self.width);
        let at = (y as usize * self.width as usize + x as usize) * 4;
        [0, 1, 2, 3].map(|channel| self.rgba[at + channel])
    }

    /// The same picture on a wall that is black where nothing is drawn.
    pub fn on_black(self) -> Still {
        self.laid(std::iter::repeat(&[0, 0, 0, 255]))
    }

    /// The same picture over another one of its size that is not transparent.
    pub fn over(self, under: &Still) -> Still {
        self.laid(under.rgba.as_chunks().0.iter())
    }

    fn laid<'a>(mut self, under: impl Iterator<Item = &'a [u8; 4]>) -> Still {
        for (pixel, under) in self.rgba.as_chunks_mut::<4>().0.iter_mut().zip(under) {
            let alpha = u16::from(pixel[3]);
            for (channel, under) in pixel[..3].iter_mut().zip(under) {
                let light = u16::from(*channel) * alpha + u16::from(*under) * (255 - alpha);
                *channel = ((light + 127) / 255) as u8;
            }
            pixel[3] = 255;
        }
        self
    }

    /// The rectangle of it that begins at `left` and `top`. It has to lie inside.
    #[track_caller]
    pub fn part(&self, [left, top]: [u32; 2], [width, height]: [u32; 2]) -> Still {
        let last =
            [(left, width), (top, height)].map(|(from, long)| u64::from(from) + u64::from(long));
        let is_inside = last[0] <= self.width.into() && last[1] <= self.height.into();
        assert!(
            is_inside,
            "up to {last:?} of {}x{}",
            self.width, self.height
        );
        let bytes = |points: u32| points as usize * 4;
        let rows = self.rgba.chunks_exact(bytes(self.width));
        let rows = rows.skip(top as usize).take(height as usize);
        let rows = rows.map(|row| &row[bytes(left)..bytes(left + width)]);
        Still {
            width,
            height,
            rgba: rows.collect::<Vec<_>>().concat(),
        }
    }

    /// The same picture with fewer points: each is the middle of those that were there. Where there are to
    /// be more, a point comes more than once. Not for a picture that can be seen through.
    pub fn smaller(&self, [width, height]: [u32; 2]) -> Still {
        let parts = |all: u32, count: u32| {
            let end =
                move |part: u32| (u64::from(all) * u64::from(part) / u64::from(count)) as usize;
            (0..count).map(move |part| end(part)..end(part + 1).max(end(part) + 1))
        };
        let (points, _) = self.rgba.as_chunks::<4>();
        let row = self.width as usize;
        let mut rgba = Vec::with_capacity(width as usize * height as usize * 4);
        for lines in parts(self.height, height) {
            for columns in parts(self.width, width) {
                let mut sums = [0u64; 4];
                for line in lines.clone() {
                    for point in &points[line * row..][columns.clone()] {
                        for (sum, channel) in sums.iter_mut().zip(point) {
                            *sum += u64::from(*channel);
                        }
                    }
                }
                let count = (lines.len() * columns.len()) as u64;
                rgba.extend(sums.map(|sum| ((sum + count / 2) / count) as u8));
            }
        }
        Still {
            width,
            height,
            rgba,
        }
    }

    pub fn write_png(&self, to: impl Write) -> Result<(), png::EncodingError> {
        let mut encoder = png::Encoder::new(to, self.width, self.height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_source_srgb(png::SrgbRenderingIntent::Perceptual);
        encoder.write_header()?.write_image_data(&self.rgba)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn on_black_a_colour_is_as_dark_as_it_is_transparent() {
        let still = |rgba: &[u8]| Still {
            width: 3,
            height: 1,
            rgba: rgba.to_vec(),
        };
        let drawn = still(&[255, 100, 3, 255, 255, 100, 3, 128, 255, 100, 3, 0]);
        let black = still(&[255, 100, 3, 255, 128, 50, 2, 255, 0, 0, 0, 255]);
        assert_eq!(drawn.clone().on_black(), black);
        let blue = still(&[0, 0, 200, 255].repeat(3));
        let both = still(&[255, 100, 3, 255, 128, 50, 101, 255, 0, 0, 200, 255]);
        assert_eq!(drawn.over(&blue), both);
    }

    #[test]
    fn a_part_is_the_rectangle_inside() {
        // Five points wide and four high; every point says where it is.
        let points = |xs: std::ops::Range<u8>, ys: std::ops::Range<u8>| {
            let points = ys.flat_map(|y| xs.clone().map(move |x| [x, y, 0, 255]));
            points.flatten().collect::<Vec<u8>>()
        };
        let still = Still {
            width: 5,
            height: 4,
            rgba: points(0..5, 0..4),
        };
        let part = still.part([1, 2], [3, 2]);
        assert_eq!((part.width, part.height), (3, 2));
        assert_eq!(part.rgba, points(1..4, 2..4));
        assert_eq!(still.part([3, 0], [2, 1]).rgba, points(3..5, 0..1));
        assert_eq!(still.part([0, 0], [5, 4]), still);
    }

    #[test]
    fn a_smaller_picture_has_the_middle_of_the_points_before() {
        let still = |width, height, reds: &[u8]| Still {
            width,
            height,
            rgba: reds.iter().flat_map(|red| [*red, 7, 0, 255]).collect(),
        };
        let large = still(4, 2, &[10, 20, 200, 201, 30, 41, 202, 203]);
        assert_eq!(large.smaller([2, 1]), still(2, 1, &[25, 202]));
        assert_eq!(large.smaller([4, 2]), large);
        // Parts that are not of one size.
        let row = still(5, 1, &[10, 20, 30, 40, 50]);
        assert_eq!(row.smaller([2, 1]), still(2, 1, &[15, 40]));
        // Where it is not smaller, a point comes more than once.
        let row = still(2, 1, &[10, 20]);
        assert_eq!(row.smaller([4, 1]), still(4, 1, &[10, 10, 20, 20]));
    }

    #[test]
    fn a_picture_of_the_largest_wall_has_a_middle_too() {
        // More than 2^32 / 255 points, so their sum does not go into 32 bits.
        let [width, height] = [8192, 2112];
        let white = Still {
            width,
            height,
            rgba: vec![255; width as usize * height as usize * 4],
        };
        assert_eq!(white.smaller([1, 1]).rgba, [255; 4]);
    }

    #[test]
    fn a_pixel_is_found_by_its_column_and_row() {
        let still = Still {
            width: 2,
            height: 3,
            rgba: (0..24).collect(),
        };
        assert_eq!(still.pixel(0, 0), [0, 1, 2, 3]);
        assert_eq!(still.pixel(1, 2), [20, 21, 22, 23]);
    }

    /// What lies outside is a mistake of the program, and no other point is given for it.
    #[test]
    fn nothing_is_taken_from_outside_the_picture() {
        let still = Still {
            width: 2,
            height: 3,
            rgba: (0..24).collect(),
        };
        let is_refused = |take: &dyn Fn()| {
            let took = std::panic::catch_unwind(std::panic::AssertUnwindSafe(take));
            took.is_err()
        };
        assert!(is_refused(&|| assert_ne!(still.pixel(2, 0), [0; 4])));
        assert!(is_refused(&|| drop(still.part([0, 1], [2, 3]))));
        assert!(is_refused(&|| drop(still.part([1, 0], [2, 3]))));
        assert!(is_refused(&|| drop(still.part([0, u32::MAX], [2, 2]))));
        assert!(!is_refused(&|| drop(still.part([1, 1], [1, 2]))));
    }

    #[test]
    fn a_still_is_written_as_a_png_with_its_alpha() {
        let still = Still {
            width: 2,
            height: 1,
            rgba: vec![255, 128, 0, 255, 0, 0, 0, 0],
        };
        let mut file = Vec::new();
        still.write_png(&mut file).unwrap();
        let mut reader = png::Decoder::new(std::io::Cursor::new(file))
            .read_info()
            .unwrap();
        let mut read = vec![0; reader.output_buffer_size().unwrap()];
        let info = reader.next_frame(&mut read).unwrap();
        assert_eq!(
            (info.width, info.height, info.color_type),
            (2, 1, png::ColorType::Rgba)
        );
        assert_eq!(read, still.rgba);
        assert_eq!(still.pixel(1, 0), [0; 4]);
    }
}
