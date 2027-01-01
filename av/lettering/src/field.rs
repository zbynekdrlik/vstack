//! A glyph as a distance field: for every point how far it is to the edge of the letter, positive
//! inside. One field serves every size on the wall, the soft edge and the glow around it.
//!
//! The field is measured on the filled shape, not on the curves: the parts of a letter in a
//! variable font overlap, and a distance to the curves would draw the overlaps as thin lines.

use skrifa::raw::model::glyph::outline::PathElement;

/// Field pixels in one em.
pub const EM: f32 = 192.0;
/// How far from the edge the distance is known, in field pixels. It limits the glow.
pub const REACH: f32 = 40.0;
/// The empty room around the letter in its field: the reach and one pixel more.
pub const MARGIN: f32 = REACH + 1.0;
/// A field is at most so wide and so high, as the texture of the atlas is wide.
pub(crate) const MOST: usize = 4096;
/// The shape is filled in a grid this many times finer than the field.
const FINE: usize = 3;
/// The square of a distance in cells of the grid that is surely over the reach.
const FAR: f32 = 1e6;
/// Straight pieces a curve is cut into.
const CURVE_STEPS: usize = 12;

pub struct Field {
    pub width: usize,
    pub height: usize,
    /// The middle of the field seen from the origin of the glyph, in field pixels, up positive.
    pub centre: [f32; 2],
    /// Distances in field pixels, by rows from the top.
    pub distance: Vec<f32>,
}

/// The straight edges of an outline, each closed contour back to its start.
fn edges(outline: &[PathElement]) -> Vec<[[f32; 2]; 2]> {
    let mut edges = Vec::new();
    let (mut start, mut at) = ([0.0f32; 2], [0.0f32; 2]);
    let mut line = |from: [f32; 2], to: [f32; 2]| {
        if from != to {
            edges.push([from, to]);
        }
    };
    for element in outline {
        match *element {
            PathElement::MoveTo { x, y } => {
                line(at, start);
                (start, at) = ([x, y], [x, y]);
            }
            PathElement::LineTo { x, y } => {
                line(at, [x, y]);
                at = [x, y];
            }
            PathElement::QuadTo { cx0, cy0, x, y } => {
                let from = at;
                for step in 1..=CURVE_STEPS {
                    let t = step as f32 / CURVE_STEPS as f32;
                    let u = 1.0 - t;
                    let point = |a: f32, b: f32, c: f32| u * u * a + 2.0 * u * t * b + t * t * c;
                    let next = [point(from[0], cx0, x), point(from[1], cy0, y)];
                    line(at, next);
                    at = next;
                }
            }
            PathElement::CurveTo {
                cx0,
                cy0,
                cx1,
                cy1,
                x,
                y,
            } => {
                let from = at;
                for step in 1..=CURVE_STEPS {
                    let t = step as f32 / CURVE_STEPS as f32;
                    let u = 1.0 - t;
                    let point = |a: f32, b: f32, c: f32, d: f32| {
                        u * u * u * a + 3.0 * u * u * t * b + 3.0 * u * t * t * c + t * t * t * d
                    };
                    let next = [point(from[0], cx0, cx1, x), point(from[1], cy0, cy1, y)];
                    line(at, next);
                    at = next;
                }
            }
            PathElement::Close => {
                line(at, start);
                at = start;
            }
        }
    }
    line(at, start);
    edges
}

/// Every corner of the outline, curves included.
pub fn points(outline: &[PathElement]) -> impl Iterator<Item = [f32; 2]> {
    edges(outline).into_iter().flatten()
}

/// The field of an outline given in parts of the em, or `None` when there is nothing to draw. A letter
/// of more than 20 em, which is an error in its font, is not drawn either.
pub fn field(outline: &[PathElement]) -> Option<Field> {
    let scale = EM * FINE as f32;
    let mut edges = edges(outline);
    for point in edges.iter_mut().flatten() {
        *point = [point[0] * scale, point[1] * scale];
    }
    let mut low = [f32::MAX; 2];
    let mut high = [f32::MIN; 2];
    for point in edges.iter().flatten() {
        for axis in 0..2 {
            low[axis] = low[axis].min(point[axis]);
            high[axis] = high[axis].max(point[axis]);
        }
    }
    let fine = FINE as f32;
    let [left, bottom] = low.map(|v| (v / fine).floor() - MARGIN);
    let [right, top] = high.map(|v| (v / fine).ceil() + MARGIN);
    // Without any point it is less than nothing.
    let fits = |side: f32| (1.0..=MOST as f32).contains(&side);
    if !fits(right - left) || !fits(top - bottom) {
        return None;
    }
    let (width, height) = ((right - left) as usize, (top - bottom) as usize);

    let filled = fill(&edges, left * fine, top * fine, width * FINE, height * FINE);
    let fine_width = width * FINE;
    let to_the_other = distances(&filled, fine_width);
    let mut distance = vec![0.0f32; width * height];
    for (i, (inside, to_the_other)) in filled.iter().zip(to_the_other).enumerate() {
        // The edge lies half a cell before the nearest cell of the other kind.
        let cell = if *inside {
            to_the_other - 0.5
        } else {
            0.5 - to_the_other
        };
        distance[(i / fine_width / FINE) * width + (i % fine_width) / FINE] += cell;
    }
    let cells = (FINE * FINE * FINE) as f32; // the mean of FINE² cells, in field pixels
    for value in &mut distance {
        *value = (*value / cells).clamp(-REACH, REACH);
    }
    Some(Field {
        width,
        height,
        centre: [left + width as f32 / 2.0, top - height as f32 / 2.0],
        distance,
    })
}

/// Which cells of the grid are inside the outline (by the winding number, as fonts want it).
fn fill(edges: &[[[f32; 2]; 2]], left: f32, top: f32, width: usize, height: usize) -> Vec<bool> {
    let mut filled = vec![false; width * height];
    let mut crossings: Vec<(f32, i32)> = Vec::new();
    for (row, cells) in filled.chunks_exact_mut(width).enumerate() {
        let y = top - row as f32 - 0.5;
        crossings.clear();
        for [from, to] in edges {
            if (from[1] <= y) != (to[1] <= y) {
                let x = from[0] + (y - from[1]) * (to[0] - from[0]) / (to[1] - from[1]);
                crossings.push((x - left, (to[1] - from[1]).signum() as i32));
            }
        }
        crossings.sort_by(|a, b| a.0.total_cmp(&b.0));
        // The first cell whose middle is right of the crossing. The margin around the letter
        // keeps every crossing inside the grid.
        let first = |x: f32| (x - 0.5).ceil() as usize;
        for (i, pair) in crossings.windows(2).enumerate() {
            let winding: i32 = crossings[..=i].iter().map(|crossing| crossing.1).sum();
            if winding != 0 {
                cells[first(pair[0].0)..first(pair[1].0)].fill(true);
            }
        }
    }
    filled
}

/// How far every cell is from the nearest one of the other kind, inside from outside and the other
/// way round. First only up and down, where it is a number of rows: one sweep down and one up,
/// whole rows at a time, because the memory of one column is all over the grid. Then along the
/// rows.
fn distances(filled: &[bool], width: usize) -> Vec<f32> {
    let mut cells = vec![FAR.sqrt(); filled.len()];
    let kinds: Vec<&[bool]> = filled.chunks_exact(width).collect();
    let step = |cells: &mut [f32], from: &[f32], kinds: [&[bool]; 2]| {
        let changes = kinds[0].iter().zip(kinds[1]).map(|(a, b)| a != b);
        for ((cell, from), change) in cells.iter_mut().zip(from).zip(changes) {
            *cell = cell.min(if change { 1.0 } else { from + 1.0 });
        }
    };
    for row in 1..kinds.len() {
        let (above, here) = cells.split_at_mut(row * width);
        let above = &above[(row - 1) * width..];
        step(&mut here[..width], above, [kinds[row - 1], kinds[row]]);
    }
    for row in (1..kinds.len()).rev() {
        let (here, below) = cells.split_at_mut(row * width);
        let here = &mut here[(row - 1) * width..];
        step(here, &below[..width], [kinds[row - 1], kinds[row]]);
    }
    let mut scan = Scan::new(width);
    for (cells, kinds) in cells.chunks_exact_mut(width).zip(kinds) {
        for cell in &mut *cells {
            *cell *= *cell;
        }
        scan.run(cells, kinds);
        for square in cells {
            *square = square.sqrt();
        }
    }
    cells
}

/// Room for one row of the distance transform.
struct Scan {
    /// A piece of the row, with the cells of the other kind beside it.
    line: Vec<f32>,
    /// The parabolas that are the lowest somewhere, and from where on each one is.
    lowest: Vec<(usize, f32)>,
}

impl Scan {
    fn new(longest: usize) -> Scan {
        Scan {
            line: Vec::with_capacity(longest),
            lowest: Vec::with_capacity(longest + 1),
        }
    }

    /// From the squares up and down to those in every direction. The cell of the other kind beside
    /// a piece is nearer to all of it than whatever is behind, so each piece stands for itself.
    fn run(&mut self, squares: &mut [f32], kinds: &[bool]) {
        let mut start = 0;
        for piece in kinds.chunk_by(|a, b| a == b) {
            let end = start + piece.len();
            let (before, after) = (start.min(1), (squares.len() - end).min(1));
            self.line.clear();
            self.line.resize(before, 0.0);
            self.line.extend_from_slice(&squares[start..end]);
            self.line.resize(before + piece.len() + after, 0.0);
            self.piece(&mut squares[start..end], before);
            start = end;
        }
    }

    /// The lower envelope of parabolas over the line (Felzenszwalb and Huttenlocher), from its
    /// cell `first` on.
    fn piece(&mut self, result: &mut [f32], first: usize) {
        let Scan { line, lowest } = self;
        // Where the parabola of `q` gets lower than the one of `p` left of it.
        let meet = |p: usize, q: usize| {
            ((line[q] + (q * q) as f32) - (line[p] + (p * p) as f32)) / (2 * (q - p)) as f32
        };
        lowest.clear();
        lowest.push((0, f32::NEG_INFINITY)); // nothing is before it, so it is never taken away
        for q in 1..line.len() {
            while lowest.pop_if(|(p, from)| meet(*p, q) <= *from).is_some() {}
            let left = lowest.last().map_or(0, |(p, _)| *p);
            lowest.push((q, meet(left, q)));
        }
        lowest.push((0, f32::INFINITY));
        let last = first + result.len();
        let cell = |x: f32| (x.ceil() as usize).clamp(first, last);
        for pair in lowest.windows(2) {
            let ((p, from), (_, to)) = (pair[0], pair[1]);
            for q in cell(from)..cell(to) {
                result[q - first] = (q.abs_diff(p) * q.abs_diff(p)) as f32 + line[p];
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A square contour in parts of the em, counter-clockwise or clockwise.
    fn square(left: f32, bottom: f32, side: f32, clockwise: bool) -> Vec<PathElement> {
        let mut corners = [
            (left, bottom),
            (left + side, bottom),
            (left + side, bottom + side),
            (left, bottom + side),
        ];
        if clockwise {
            corners.reverse();
        }
        let mut path = vec![PathElement::MoveTo {
            x: corners[0].0,
            y: corners[0].1,
        }];
        path.extend(
            corners[1..]
                .iter()
                .map(|&(x, y)| PathElement::LineTo { x, y }),
        );
        path.push(PathElement::Close);
        path
    }

    impl Field {
        /// The distance at a point given in parts of the em.
        fn at(&self, x: f32, y: f32) -> f32 {
            let column = x * EM - self.centre[0] + self.width as f32 / 2.0;
            let row = self.centre[1] - y * EM + self.height as f32 / 2.0;
            self.distance[row as usize * self.width + column as usize]
        }
    }

    fn near(value: f32, expected: f32) {
        assert!(
            (value - expected).abs() < 0.8,
            "{value}, expected {expected}"
        );
    }

    #[test]
    fn a_square_has_the_distances_geometry_says() {
        let field = field(&square(0.1, 0.2, 0.5, false)).unwrap();
        near(field.at(0.15, 0.45), 0.05 * EM);
        near(field.at(0.35, 0.65), 0.05 * EM);
        near(field.at(0.05, 0.45), -0.05 * EM);
        near(field.at(0.35, 0.10), -0.10 * EM);
        // Outside a corner it is the distance to the corner, not to a side.
        let corner = (0.05f32 * 0.05 * 2.0).sqrt() * EM;
        near(field.at(0.05, 0.15), -corner);
        assert_eq!(
            field.at(0.35, 0.45),
            REACH,
            "deep inside it stops at the reach"
        );
    }

    #[test]
    fn every_cell_knows_the_nearest_one_of_the_other_kind() {
        let (width, height) = (37, 23);
        // Any pattern will do: some cells far from the others, some rows and columns empty.
        for share in [1, 4, 50, 97] {
            let cell = |i: usize| (i * 7919 + i / width * 104_729) % 101 < share;
            let filled: Vec<bool> = (0..width * height).map(cell).collect();
            let nearest = |i: usize| {
                let others = (0..filled.len()).filter(|j| filled[*j] != filled[i]);
                let squares = others.map(|j| {
                    let across = (i % width).abs_diff(j % width);
                    let down = (i / width).abs_diff(j / width);
                    across * across + down * down
                });
                (squares.min().unwrap() as f32).sqrt()
            };
            let expected: Vec<f32> = (0..filled.len()).map(nearest).collect();
            assert_eq!(distances(&filled, width), expected, "{share}");
        }
        // Where there is none, everything is over the reach.
        for width in [1, 1100] {
            let far = distances(&vec![false; 1100], width);
            assert!(far.iter().all(|distance| *distance == FAR.sqrt()));
        }
    }

    #[test]
    fn the_edge_is_where_the_outline_is() {
        // The left side is 24 field pixels from the origin, the right one 120.
        let field = field(&square(0.125, 0.25, 0.5, false)).unwrap();
        let row = field.height / 2 * field.width;
        let row = &field.distance[row..row + field.width];
        let left = field.centre[0] - field.width as f32 / 2.0;
        let sides: Vec<f32> = row
            .windows(2)
            .enumerate()
            .filter(|(_, pair)| (pair[0] < 0.0) != (pair[1] < 0.0))
            .map(|(i, pair)| left + i as f32 + 0.5 + pair[0] / (pair[0] - pair[1]))
            .collect();
        assert_eq!(sides.len(), 2);
        assert!((sides[0] - 24.0).abs() < 0.05, "{sides:?}");
        assert!((sides[1] - 120.0).abs() < 0.05, "{sides:?}");
    }

    #[test]
    fn the_field_has_room_for_the_whole_reach_on_every_side() {
        let field = field(&square(0.0, 0.0, 0.25, false)).unwrap();
        let side = 0.25 * EM;
        assert!(field.width as f32 >= side + 2.0 * REACH && field.height == field.width);
        let edge = (0..field.width).chain((field.height - 1) * field.width..field.distance.len());
        for i in edge {
            assert_eq!(field.distance[i], -REACH, "cell {i}");
        }
        near(field.centre[0], side / 2.0);
        near(field.centre[1], side / 2.0);
    }

    #[test]
    fn overlapping_parts_of_a_letter_are_one_shape() {
        let mut path = square(0.1, 0.1, 0.3, false);
        path.extend(square(0.3, 0.1, 0.3, false));
        let field = field(&path).unwrap();
        // The middle of the overlap: 0.15 em from the outer edges. The sides of the squares run
        // 0.05 em away and must not count.
        near(field.at(0.35, 0.25), 0.15 * EM);
    }

    #[test]
    fn a_contour_the_other_way_round_is_a_hole() {
        let mut path = square(0.0, 0.0, 0.6, false);
        path.extend(square(0.2, 0.2, 0.2, true));
        let field = field(&path).unwrap();
        near(field.at(0.3, 0.3), -0.1 * EM);
        near(field.at(0.1, 0.3), 0.1 * EM);
    }

    #[test]
    fn curves_are_followed() {
        // A circle of radius 0.3 em from four cubic curves.
        let (r, k) = (0.3f32, 0.3 * 0.552_285);
        let arc = |cx0, cy0, cx1, cy1, x, y| PathElement::CurveTo {
            cx0,
            cy0,
            cx1,
            cy1,
            x,
            y,
        };
        let circle = [
            PathElement::MoveTo { x: r, y: 0.0 },
            arc(r, k, k, r, 0.0, r),
            arc(-k, r, -r, k, -r, 0.0),
            arc(-r, -k, -k, -r, 0.0, -r),
            arc(k, -r, r, -k, r, 0.0),
            PathElement::Close,
        ];
        let field = field(&circle).unwrap();
        for step in 0..16 {
            let angle = step as f32 * std::f32::consts::TAU / 16.0;
            near(field.at(0.2 * angle.cos(), 0.2 * angle.sin()), 0.1 * EM);
            near(field.at(0.4 * angle.cos(), 0.4 * angle.sin()), -0.1 * EM);
        }
        // The same with the quadratic curves of TrueType: a leaf 0.4 em wide, 0.2 em high.
        let quad = |cx0, cy0, x, y| PathElement::QuadTo { cx0, cy0, x, y };
        let leaf = [
            PathElement::MoveTo { x: 0.0, y: 0.0 },
            quad(0.2, -0.2, 0.4, 0.0),
            quad(0.2, 0.2, 0.0, 0.0),
        ];
        let field = super::field(&leaf).unwrap();
        near(field.at(0.2, 0.0), 0.1 * EM);
        near(field.at(0.2, 0.15), -0.05 * EM);
    }

    /// A font with an error in it has such letters, and their field would take all memory.
    #[test]
    fn a_letter_too_large_for_the_texture_has_no_field() {
        let size = |right: f32, top: f32| {
            let bar = [
                PathElement::MoveTo { x: 0.0, y: 0.0 },
                PathElement::LineTo { x: right, y: 0.0 },
                PathElement::LineTo { x: right, y: top },
                PathElement::LineTo { x: 0.0, y: top },
            ];
            field(&bar).map(|field| [field.width, field.height])
        };
        // With the margin on both sides it is exactly as wide as the texture.
        let most = 20.906_25;
        assert_eq!(size(most, 0.125), Some([4096, 24 + 82]));
        assert_eq!(size(0.125, most), Some([24 + 82, 4096]));
        for [right, top] in [[most + 0.005, 0.125], [0.125, most + 0.005], [1e6, 1e6]] {
            assert_eq!(size(right, top), None, "{right} {top}");
        }
    }

    #[test]
    fn nothing_to_draw_has_no_field() {
        assert!(field(&[]).is_none());
        let point = [PathElement::MoveTo { x: 0.5, y: 0.5 }, PathElement::Close];
        assert!(field(&point).is_none());
    }
}
