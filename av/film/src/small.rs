//! A small picture of a loop, to choose it by. The processor makes it: of a block of 4 x 4 points
//! only the average light is needed, and that is a few additions. So a thousand loops can be
//! looked at without the graphics card, which is busy with what the audience sees.

use crate::{Facts, Kind, Picture};
use std::ops::Range;

/// Red, green and blue of 8 bits for each point, line by line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Small {
    pub size: [u32; 2],
    pub rgb: Vec<u8>,
}

impl Picture {
    /// The picture in another size, which is best much smaller than its own. It covers all of it;
    /// what is too much on two of its sides is cut off.
    pub fn small(&self, facts: Facts, size: [u32; 2]) -> Small {
        let side = facts.kind.side();
        let line = (facts.stored()[0] / side) as usize;
        // Only blocks that are picture as a whole; a tiny picture has at least one.
        let [columns, rows] = facts.size.map(|points| f64::from((points / side).max(1)));
        let [width, height] = size.map(f64::from);
        let scale = (columns / width).min(rows / height);
        let part = |at: u32, all: f64, of: f64| -> Range<usize> {
            let start = (all - of * scale) / 2.0 + f64::from(at) * scale;
            let first = start as usize;
            first..((start + scale) as usize).clamp(first + 1, all as usize)
        };
        let words = facts.kind.words();
        let mut rgb = Vec::with_capacity(size[0] as usize * size[1] as usize * 3);
        for y in 0..size[1] {
            for x in 0..size[0] {
                let mut light = [0_u64; 3];
                let (across, down) = (part(x, columns, width), part(y, rows, height));
                let count = (across.len() * down.len()) as u64;
                for row in down {
                    for block in across.clone() {
                        let at = (row * line + block) * words;
                        // One that was never read has no words, and is black.
                        let block = self.words.get(at..at + words).unwrap_or_default();
                        let block = average(facts.kind, block);
                        for (sum, one) in light.iter_mut().zip(block) {
                            *sum += u64::from(one);
                        }
                    }
                }
                rgb.extend(light.map(|sum| (sum / count) as u8));
            }
        }
        Small { size, rgb }
    }
}

/// The light of a block on black. Its transparency counts for all of its points alike, which is
/// close enough for a small picture.
fn average(kind: Kind, words: &[u32]) -> [u32; 3] {
    match (kind, words) {
        (Kind::Bc1, &[colours, points]) => colour(colours, points, false),
        (Kind::Bc3, &[low, high, colours, points]) => {
            let alpha = alpha(u64::from(high) << 32 | u64::from(low));
            colour(colours, points, true).map(|light| light * alpha / 255)
        }
        (Kind::Plain, &[point]) => {
            let [red, green, blue, alpha] = point.to_le_bytes().map(u32::from);
            [red, green, blue].map(|light| light * alpha / 255)
        }
        _ => [0; 3],
    }
}

/// Two colours, and for each point which of the two or what between them it has.
fn colour(colours: u32, points: u32, always_four: bool) -> [u32; 3] {
    let (first, second) = (colours & 0xffff, colours >> 16);
    let low = points & 0x5555_5555;
    let high = points >> 1 & 0x5555_5555;
    let one = (low & !high).count_ones();
    let two = (high & !low).count_ones();
    let three = (low & high).count_ones();
    let zero = 16 - one - two - three;
    // How much of the first and of the second colour there is, and in what parts.
    let (a, b, parts) = if always_four || first > second {
        (3 * zero + 2 * two + three, 3 * one + two + 2 * three, 48)
    } else {
        // The third one is transparent here.
        (2 * zero + two, 2 * one + two, 32)
    };
    let (first, second) = (points_of(first), points_of(second));
    [0, 1, 2].map(|i| (first[i] * a + second[i] * b) / parts)
}

/// Red, green and blue of 5, 6 and 5 bits, as 8 bits each.
fn points_of(colour: u32) -> [u32; 3] {
    let (red, green, blue) = (colour >> 11, colour >> 5 & 63, colour & 31);
    [
        red << 3 | red >> 2,
        green << 2 | green >> 4,
        blue << 3 | blue >> 2,
    ]
}

/// The average of 16 values, each of which is one of eight between two ends.
fn alpha(block: u64) -> u32 {
    let (first, second) = ((block & 255) as u32, (block >> 8 & 255) as u32);
    let value = |point: u64| {
        let between = |parts: u32, at: u32| (first * (parts - at) + second * at) / parts;
        match ((block >> (16 + 3 * point) & 7) as u32, first > second) {
            (0, _) => first,
            (1, _) => second,
            (at, true) => between(7, at - 1),
            (6, false) => 0,
            (7, false) => 255,
            (at, false) => between(5, at - 1),
        }
    };
    (0..16).map(value).sum::<u32>() / 16
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts(kind: Kind, size: [u32; 2]) -> Facts {
        Facts {
            size,
            kind,
            count: 1,
            seconds: 1.0,
        }
    }

    const RED: u32 = 0xf800;
    const BLUE: u32 = 0x001f;

    #[test]
    fn a_block_is_as_light_as_its_points_together() {
        // The larger colour first: four steps from one to the other.
        let four = BLUE << 16 | RED;
        for (points, expected) in [
            (0, [255, 0, 0]),
            (0x5555_5555, [0, 0, 255]),
            (0xaaaa_aaaa, [170, 0, 85]),
            (0xffff_ffff, [85, 0, 170]),
            // Four points of each.
            (0xffaa_5500, [127, 0, 127]),
        ] {
            assert_eq!(average(Kind::Bc1, &[four, points]), expected, "{points:x}");
        }
        // The smaller one first: the middle of both, and nothing at all.
        let three = RED << 16 | BLUE;
        for (points, expected) in [
            (0, [0, 0, 255]),
            (0x5555_5555, [255, 0, 0]),
            (0xaaaa_aaaa, [127, 0, 127]),
            (0xffff_ffff, [0, 0, 0]),
        ] {
            assert_eq!(average(Kind::Bc1, &[three, points]), expected, "{points:x}");
        }
        // Twice the same colour: nothing at all is there as well.
        let same = RED << 16 | RED;
        assert_eq!(average(Kind::Bc1, &[same, 0]), [255, 0, 0]);
        assert_eq!(average(Kind::Bc1, &[same, 0xffff_ffff]), [0; 3]);
        // With transparency there are always four.
        let whole = [0xffff, 0, three, 0xaaaa_aaaa];
        assert_eq!(average(Kind::Bc3, &whole), [85, 0, 170]);
        assert_eq!(average(Kind::Plain, &[0x80ff_4020]), [16, 32, 128]);
        assert_eq!(points_of(0xffff), [255; 3]);
        assert_eq!(points_of(0x8410), [132, 130, 132]);
    }

    #[test]
    fn a_transparent_block_is_darker() {
        let points = |value: u64| (0..16).fold(0, |all, i| all | value << (3 * i));
        // Eight steps from the first end down to the second one.
        let down = |value| alpha(points(value) << 16 | 40 << 8 | 250);
        assert_eq!([0, 1, 2, 7].map(down), [250, 40, 220, 70]);
        // Six steps up, then nothing and everything.
        let up = |value| alpha(points(value) << 16 | 250 << 8 | 50);
        assert_eq!([0, 1, 2, 5, 6, 7].map(up), [50, 250, 90, 210, 0, 255]);
        // Both ends alike: nothing and everything as well.
        let same = |value| alpha(points(value) << 16 | 90 << 8 | 90);
        assert_eq!([0, 1, 5, 6, 7].map(same), [90, 90, 90, 0, 255]);
        let half = [255 << 8, 0, RED, 0];
        assert_eq!(
            average(Kind::Bc3, &half),
            [0; 3],
            "all points have the end 0"
        );
        // Eight points with the end 255 and eight with 0.
        let block = points(1) & 0xff_ffff;
        let block = block << 16 | 255 << 8;
        let words = [block as u32, (block >> 32) as u32, RED, 0];
        assert_eq!(average(Kind::Bc3, &words), [127, 0, 0]);
    }

    /// A picture of points, each with its column as red and its row as green.
    fn plain(size: [u32; 2]) -> (Facts, Picture) {
        let points =
            (0..size[1]).flat_map(|y| (0..size[0]).map(move |x| [x as u8, y as u8, 0, 255]));
        let words = points.map(u32::from_le_bytes).collect();
        (facts(Kind::Plain, size), Picture { words })
    }

    #[test]
    fn it_covers_all_and_the_rest_is_cut_off() {
        let small = |size, to: [u32; 2]| {
            let (facts, picture) = plain(size);
            let small = picture.small(facts, to);
            assert_eq!(small.size, to);
            let points = small.rgb.as_chunks::<3>().0.iter();
            points.map(|[x, y, _]| (*x, *y)).collect::<Vec<_>>()
        };
        // Two points on each side are one.
        assert_eq!(small([4, 4], [2, 2]), [(0, 0), (2, 0), (0, 2), (2, 2)]);
        // All of the four points on each side count, not only the first ones.
        assert_eq!(small([8, 8], [2, 2]), [(1, 1), (5, 1), (1, 5), (5, 5)]);
        // Too wide by two on each side, and too high by one.
        assert_eq!(small([8, 4], [2, 2]), [(2, 0), (4, 0), (2, 2), (4, 2)]);
        assert_eq!(small([4, 6], [2, 2]), [(0, 1), (2, 1), (0, 3), (2, 3)]);
        // Larger than the picture: its points are there more than once.
        assert_eq!(small([2, 1], [4, 2])[..4], [(0, 0), (0, 0), (1, 0), (1, 0)]);
    }

    /// As it is before the first one is read.
    #[test]
    fn what_is_missing_of_a_picture_is_black() {
        let (facts, picture) = plain([4, 4]);
        assert_eq!(Picture::default().small(facts, [2, 2]).rgb, [0; 12]);
        let words = picture.words[..8].to_vec();
        let small = Picture { words }.small(facts, [1, 2]);
        assert_eq!(small.rgb, [1, 0, 0, 0, 0, 0]);
    }

    #[test]
    fn what_is_beyond_the_picture_does_not_count() {
        // 20 x 8 points are stored as 32 x 16: eight blocks in a line, four lines.
        let facts = facts(Kind::Bc1, [20, 8]);
        let block = |x: u32, y: u32| match (x < 5, y < 2) {
            (true, true) => [RED << 16 | RED, 0],
            _ => [BLUE << 16 | BLUE, 0],
        };
        let words = (0..4).flat_map(|y| (0..8).flat_map(move |x| block(x, y)));
        let words = words.collect();
        let small = Picture { words }.small(facts, [5, 2]);
        assert_eq!(small.rgb, [255, 0, 0].repeat(10));
        // Less than a block is one.
        let tiny = self::facts(Kind::Bc1, [3, 2]);
        let words = [RED << 16 | RED, 0].repeat(16);
        assert_eq!(Picture { words }.small(tiny, [1, 1]).rgb, [255, 0, 0]);
    }
}
