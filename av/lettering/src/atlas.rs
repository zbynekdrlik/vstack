//! The distance fields of all letters that are needed, in one texture.

use crate::field::{Field, MOST, field};
use crate::fonts::Face;
use half::f16;
use std::collections::HashMap;

/// The width of the texture; the height is as much as the letters need.
const WIDTH: usize = MOST;
/// Every graphics card that wgpu drives takes a texture this high (its default limit).
const MAX_HEIGHT: usize = 8192;

/// A glyph of a face, by the position of the face in the list given to [`Atlas::new`].
pub type GlyphKey = (usize, u32);

/// Points on the edge of a letter at which a spark can light up, at most.
const RIM: usize = 48;

/// Where a glyph is in the texture and how it sits on its origin.
#[derive(Debug, Clone, PartialEq)]
pub struct Spot {
    /// The middle of its field in the texture, as parts of the texture.
    pub uv: [f32; 2],
    /// Field pixels.
    pub size: [f32; 2],
    /// The middle seen from the origin of the glyph, in field pixels, up positive.
    pub centre: [f32; 2],
    /// Points on the edge of the letter, from the middle of the field, in field pixels.
    pub rim: Vec<[f32; 2]>,
}

pub struct Atlas {
    pub width: usize,
    pub height: usize,
    /// By rows from the top, in field pixels, positive inside of a letter.
    pub distance: Vec<f16>,
    spots: HashMap<GlyphKey, Spot>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("too many different letters for one texture ({0} glyphs)")]
pub struct AtlasFull(pub usize);

impl Atlas {
    /// Measures and packs the glyphs. This takes tens of milliseconds a glyph and belongs to the
    /// preparation, never to the drawing of a picture.
    pub fn new(faces: &[Face], mut keys: Vec<GlyphKey>) -> Result<Atlas, AtlasFull> {
        keys.sort_unstable();
        keys.dedup();
        let mut fields = measure(faces, &keys);
        // Rows of similar height waste the least room; the key keeps the order always the same.
        fields.sort_by_key(|(key, field)| (std::cmp::Reverse(field.height), *key));
        let (places, height) = pack(fields.iter().map(|(_, f)| [f.width, f.height]));
        if height > MAX_HEIGHT {
            return Err(AtlasFull(fields.len()));
        }
        let height = height.max(1);
        let mut distance = vec![f16::from_f32(-crate::field::REACH); WIDTH * height];
        let mut spots = HashMap::new();
        for ((key, field), [x, y]) in fields.iter().zip(places) {
            for (row, line) in field.distance.chunks_exact(field.width).enumerate() {
                let start = (y + row) * WIDTH + x;
                for (cell, value) in distance[start..start + field.width].iter_mut().zip(line) {
                    *cell = f16::from_f32(*value);
                }
            }
            let size = [field.width as f32, field.height as f32];
            let uv = [
                (x as f32 + size[0] / 2.0) / WIDTH as f32,
                (y as f32 + size[1] / 2.0) / height as f32,
            ];
            spots.insert(
                *key,
                Spot {
                    uv,
                    size,
                    centre: field.centre,
                    rim: rim(field),
                },
            );
        }
        Ok(Atlas {
            width: WIDTH,
            height,
            distance,
            spots,
        })
    }

    /// `None` for a glyph that draws nothing, like a space.
    pub fn spot(&self, key: GlyphKey) -> Option<&Spot> {
        self.spots.get(&key)
    }
}

/// Points on the edge of the letter, spread evenly over its height.
fn rim(field: &Field) -> Vec<[f32; 2]> {
    let [middle_x, middle_y] = [field.width, field.height].map(|size| size as f32 / 2.0);
    let on_edge: Vec<[f32; 2]> = field
        .distance
        .iter()
        .enumerate()
        .filter(|(_, distance)| distance.abs() <= 0.5)
        .map(|(i, _)| {
            let (x, y) = ((i % field.width) as f32, (i / field.width) as f32);
            [x + 0.5 - middle_x, middle_y - y - 0.5]
        })
        .collect();
    let step = on_edge.len().div_ceil(RIM).max(1);
    on_edge.into_iter().step_by(step).collect()
}

/// The most threads that measure glyphs. When the covered lines are counted, all threads count in
/// the same places of the memory and wait for each other: four took eight times the work of one.
const THREADS: usize = if cfg!(coverage) { 1 } else { 4 };

/// The fields of the glyphs that draw something, measured on several threads.
fn measure(faces: &[Face], keys: &[GlyphKey]) -> Vec<(GlyphKey, Field)> {
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get().min(THREADS));
    let share = keys.len().div_ceil(threads).max(1);
    std::thread::scope(|scope| {
        let workers: Vec<_> = keys
            .chunks(share)
            .map(|keys| {
                scope.spawn(move || {
                    keys.iter()
                        .filter_map(|key| Some((*key, field(&faces[key.0].outline(key.1))?)))
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        workers
            .into_iter()
            .flat_map(|worker| worker.join().expect("measuring a glyph panicked"))
            .collect()
    })
}

/// Places boxes in rows of `WIDTH`; returns the top left corners and the height of all rows.
fn pack(sizes: impl Iterator<Item = [usize; 2]>) -> (Vec<[usize; 2]>, usize) {
    let (mut x, mut y, mut row) = (0, 0, 0);
    let places = sizes
        .map(|[width, height]| {
            if x + width > WIDTH {
                (x, y, row) = (0, y + row, 0);
            }
            let place = [x, y];
            x += width;
            row = row.max(height);
            place
        })
        .collect();
    (places, y + row)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fonts::Fonts;

    #[test]
    fn boxes_never_overlap_and_stay_inside() {
        let sizes: Vec<[usize; 2]> = (0..60).map(|i| [150 + i * 7 % 90, 300 - i * 3]).collect();
        let (places, height) = pack(sizes.iter().copied());
        assert_eq!(places.len(), sizes.len());
        let boxes: Vec<_> = places.iter().zip(&sizes).collect();
        for (i, (a, s)) in boxes.iter().enumerate() {
            assert!(a[0] + s[0] <= WIDTH && a[1] + s[1] <= height, "box {i}");
            for (b, t) in &boxes[..i] {
                let apart = a[0] + s[0] <= b[0]
                    || b[0] + t[0] <= a[0]
                    || a[1] + s[1] <= b[1]
                    || b[1] + t[1] <= a[1];
                assert!(apart, "box {i} overlaps another");
            }
        }
        let lowest = boxes.iter().map(|(place, size)| place[1] + size[1]).max();
        assert_eq!(Some(height), lowest, "no empty room below");
        assert!(height < 1500, "the rows are filled: {height}");
    }

    #[test]
    fn a_row_is_filled_to_its_last_pixel() {
        let sizes = [[WIDTH - 1000, 5], [1000, 7], [1, 2]];
        let (places, height) = pack(sizes.into_iter());
        assert_eq!(places, [[0, 0], [WIDTH - 1000, 0], [0, 7]]);
        assert_eq!(height, 9);
    }

    #[test]
    fn each_glyph_is_where_its_spot_says() {
        let face = Fonts::built_in().fallback();
        let glyph = |text: &str| face.shape(text).0[0].glyph;
        let (h, o, space) = (glyph("H"), glyph("O"), glyph(" "));
        let keys = vec![(0, h), (0, o), (0, h), (0, space)];
        let atlas = Atlas::new(std::slice::from_ref(&face), keys).unwrap();
        assert!(atlas.spot((0, space)).is_none());
        let centre = |spot: &Spot| {
            let x = spot.uv[0] * atlas.width as f32;
            let y = spot.uv[1] * atlas.height as f32;
            atlas.distance[y as usize * atlas.width + x as usize].to_f32()
        };
        // The middle of an H is its bar, the middle of an O is a hole.
        assert!(centre(atlas.spot((0, h)).unwrap()) > 5.0);
        assert!(centre(atlas.spot((0, o)).unwrap()) < -3.0);
    }

    #[test]
    fn the_rim_is_on_the_edge_from_the_top_to_the_bottom() {
        let face = Fonts::built_in().fallback();
        let glyph = face.shape("O").0[0].glyph;
        let atlas = Atlas::new(std::slice::from_ref(&face), vec![(0, glyph)]).unwrap();
        let spot = atlas.spot((0, glyph)).unwrap();
        assert!(
            (RIM / 2..=RIM).contains(&spot.rim.len()),
            "{}",
            spot.rim.len()
        );
        for [x, y] in &spot.rim {
            let column = spot.uv[0] * atlas.width as f32 + x;
            let row = spot.uv[1] * atlas.height as f32 - y;
            let distance = atlas.distance[row as usize * atlas.width + column as usize];
            assert!(distance.to_f32().abs() <= 0.5, "{distance} at {x} {y}");
        }
        let high = spot.size[1] / 2.0 - crate::field::MARGIN;
        let ends = |sign: f32| {
            spot.rim
                .iter()
                .map(|p| p[1] * sign)
                .fold(f32::MIN, f32::max)
        };
        assert!(ends(1.0) > high * 0.9 && ends(-1.0) > high * 0.9);
    }

    #[test]
    fn an_atlas_without_letters_is_still_a_texture() {
        let atlas = Atlas::new(&[], Vec::new()).unwrap();
        assert_eq!((atlas.height, atlas.distance.len()), (1, WIDTH));
    }
}
