//! What the shader is told about a layer, and what need not be drawn at all. Nothing of the card.

use crate::layer::{Form, What};
use crate::{Bloom, Coarse, Cut, Layer, Look, Mask, Place, Scatter, Share, Window};
use std::collections::HashMap;
use std::hash::Hash;

/// A picture is made smaller before it is blurred, until the blur goes at most so many points far.
const FAR: f32 = 12.0;

/// One layer as the shader reads it.
#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
pub struct Raw {
    pub canvas: [f32; 2],
    pub middle: [f32; 2],
    pub half: [f32; 2],
    pub turn: [f32; 2],
    pub first: [f32; 2],
    pub last: [f32; 2],
    pub stored: [f32; 2],
    pub grain: [f32; 2],
    pub share: f32,
    pub brightness: f32,
    pub contrast: f32,
    pub saturation: f32,
    pub colour: [f32; 4],
    pub tint: [f32; 4],
    pub soft: [f32; 4],
    pub vignette: [f32; 3],
    pub kind: u32,
    pub invert: [f32; 3],
    pub hue: f32,
    pub mask: Shape,
    pub glow: Glow,
    /// How much is seen of what is black, and how much more of what is white.
    pub clear: [f32; 2],
    /// How far its points are scattered across and down, and between which numbers their light lies.
    pub scatter: [f32; 4],
    pub blend: u32,
    pub seed: u32,
    pub vivid: f32,
    pub rest: u32,
}

/// The light of a layer as the shader reads it: a picture of it, over all of the layer.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
pub struct Glow {
    pub first: [f32; 2],
    pub last: [f32; 2],
    pub stored: [f32; 2],
    pub share: f32,
    /// For the one who makes this picture.
    pub from: f32,
    pub knee: f32,
    pub rest: f32,
}

/// The mask of a layer as the shader reads it, in points from the middle of the layer.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
pub struct Shape {
    /// Left, top, right and bottom. Where it reaches to the edge of the layer it has none of its own.
    pub edges: [f32; 4],
    /// The point of its picture in the middle of the layer, and how many of them lie on one point of it.
    pub middle: [f32; 2],
    pub scale: [f32; 2],
    pub size: [f32; 2],
    pub stored: [f32; 2],
    /// How much of the layer is seen beside it, and how much more where it is white.
    pub beside: f32,
    pub more: f32,
    pub kind: u32,
    pub grey: u32,
}

/// As in `layers.wgsl`.
pub const COLOUR: u32 = 3;
pub const SHADOW: u32 = 4;
pub const NONE: u32 = 5;

/// How light a colour is, as in `layers.wgsl`.
const LIGHT: [f32; 3] = [0.3, 0.59, 0.11];

impl Shape {
    /// All of the layer is seen.
    const WHOLE: Shape = Shape {
        edges: [0.0; 4],
        middle: [0.0; 2],
        scale: [0.0; 2],
        size: [1.0; 2],
        stored: [1.0; 2],
        beside: 1.0,
        more: 0.0,
        kind: NONE,
        grey: 0,
    };

    /// On a layer with these halves of its sides; `None` when it leaves nothing of it.
    fn of(mask: &Mask, half: [f32; 2]) -> Option<Shape> {
        let (kind, light, stored, size, grey) = match &mask.picture.0 {
            What::Colour(rgb) => {
                let light: f32 = (0..3).map(|i| rgb[i] * LIGHT[i]).sum();
                (COLOUR, light.clamp(0.0, 1.0), [1.0; 2], [1.0; 2], false)
            }
            What::Texture {
                stored,
                size,
                form,
                grey,
                ..
            } => (*form as u32, 1.0, *stored, *size, *grey),
        };
        let Cut {
            left,
            top,
            right,
            bottom,
        } = mask.at;
        let sides = [[left, right], [top, bottom]];
        let wide = sides.map(|[from, to]| to - from);
        if !wide.iter().all(|wide| wide.is_finite() && *wide != 0.0) {
            return mask.inverted.then_some(Shape::WHOLE);
        }
        // From where to where it lies, without what reaches to an edge of the layer.
        let edge = |side: usize| {
            let [from, to] = sides[side];
            let (first, last) = (from.min(to), from.max(to));
            let at = |part: f32| (part * 2.0 - 1.0) * half[side];
            [
                if first > HAIR { at(first) } else { -AWAY },
                if last < 1.0 - HAIR { at(last) } else { AWAY },
            ]
        };
        let [[left, right], [top, bottom]] = [edge(0), edge(1)];
        Some(Shape {
            edges: [left, top, right, bottom],
            middle: [0, 1].map(|side| (0.5 - sides[side][0]) / wide[side] * size[side]),
            scale: [0, 1].map(|side| size[side] / (wide[side] * 2.0 * half[side])),
            size,
            stored,
            beside: f32::from(u8::from(mask.inverted)),
            more: if mask.inverted { -light } else { light },
            kind,
            grey: u32::from(grey),
        })
    }
}

impl Glow {
    const NONE: Glow = Glow {
        first: [0.0; 2],
        last: [1.0; 2],
        stored: [1.0; 2],
        share: 0.0,
        from: 0.0,
        knee: 0.0,
        rest: 0.0,
    };
}

/// The bloom of this look, when there is something that can shine.
pub fn shining(look: &Look) -> Option<Bloom> {
    let Bloom {
        from,
        knee,
        blur,
        share,
    } = look.bloom?;
    let are_numbers = [from, knee, blur, share].iter().all(|n| n.is_finite());
    let from = from.max(0.0);
    let knee = knee.clamp(0.0, from);
    (are_numbers && share > 0.0 && from - knee < 1.0).then_some(Bloom {
        from,
        knee,
        blur: blur.max(0.0),
        share,
    })
}

/// Which points around one count for it in a coarse picture.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Grid {
    /// From one of them to the next, in points of the canvas.
    pub step: f32,
    /// So many of them to each side, and up and down.
    pub count: [f32; 2],
    /// So many steps away one counts about half as much.
    pub wide: [f32; 2],
}

/// More of them to each side are never read, as in `blur.wgsl`.
const MANY: f32 = 128.0;
/// So many times as far as `Grid::wide` nothing counts any more.
const LAST: f32 = 2.62;

impl Grid {
    /// How far away the last one is, in points of the canvas.
    pub fn far(&self) -> f32 {
        self.step * self.count[0].max(self.count[1])
    }
}

/// What makes the picture of this look coarse, when something does.
pub fn coarse(look: &Look) -> Option<Grid> {
    let Coarse {
        across,
        down,
        step,
        width,
    } = look.coarse?;
    let are_numbers = [across, down, step, width].iter().all(|n| n.is_finite());
    (are_numbers && width > 0.0).then_some(())?;
    let step = step.max(1.0);
    // A number that was reckoned is rarely exact.
    let count = [across, down].map(|far| (far / step + 1e-3).floor().clamp(0.0, MANY));
    let wide = count.map(|count| count * width);
    let count = [0, 1].map(|side| count[side].min((wide[side] * LAST).floor()));
    (count != [0.0; 2]).then_some(Grid { step, count, wide })
}

/// How the points of this look are scattered, when they are.
pub fn scattered(look: &Look) -> Option<Scatter> {
    let Scatter {
        across,
        down,
        light,
        seed,
    } = look.scatter?;
    let are_numbers = [across, down, light[0], light[1]]
        .iter()
        .all(|n| n.is_finite());
    are_numbers.then_some(Scatter {
        across: across.max(0.0),
        down: down.max(0.0),
        light: light.map(|light| light.max(0.0)),
        seed,
    })
}

/// So far that no layer reaches there.
const AWAY: f32 = 1e9;
/// A side so near to the edge of the layer lies on it: a number that was reckoned is rarely exact.
const HAIR: f32 = 1e-5;

/// What one pass shows: so much of the canvas, from its top left corner, in a place of its target.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct View {
    pub canvas: [f32; 2],
    /// Left, top, width and height.
    pub to: [f32; 4],
}

impl View {
    /// How many points of the canvas one point of the target is, across and down.
    fn grain(&self) -> [f32; 2] {
        [0, 1].map(|side| self.canvas[side] / self.to[side + 2])
    }

    /// The same, where it is the finest.
    pub fn finest(&self) -> f32 {
        let [across, down] = self.grain();
        across.min(down)
    }
}

/// A window with whole points of the target, and only what lies on a target of this size. `None` when
/// that is nothing.
pub fn opened(window: &Window, target: [f32; 2]) -> Option<Window> {
    let side = |side: usize| {
        let (from, long) = (window.from[side], window.from[side + 2]);
        let first = window.to[side].round();
        let last = (window.to[side] + window.to[side + 2]).round();
        let scale = long / (last - first);
        let (start, end) = (first.max(0.0), last.min(target[side]));
        let shows = from.is_finite() && scale.is_finite() && scale > 0.0 && end > start;
        let seen = [from + (start - first) * scale, (end - start) * scale];
        shows.then_some((seen, [start, end - start]))
    };
    let (([left, width], [x, wide]), ([top, height], [y, high])) = (side(0)?, side(1)?);
    Some(Window {
        from: [left, top, width, height],
        to: [x, y, wide, high],
    })
}

/// Each of them once, and for every one of `all` which of those it is.
pub fn once<T: Copy + Eq + Hash>(all: impl IntoIterator<Item = T>) -> (Vec<T>, Vec<usize>) {
    let (mut known, mut each) = (HashMap::new(), Vec::new());
    let number = |one| {
        *known.entry(one).or_insert_with(|| {
            each.push(one);
            each.len() - 1
        })
    };
    let which = all.into_iter().map(number).collect();
    (each, which)
}

/// How many points of the canvas one point of the blurred picture is, never fewer than `finest`; `None`
/// without a blur.
pub fn smaller(blur: f32, finest: f32) -> Option<f32> {
    (blur > 0.0 && blur.is_finite()).then(|| (blur / FAR).max(finest))
}

/// The same for light. Nobody sees in it that its points are larger, and it is made much faster.
pub fn duller(blur: f32, finest: f32) -> f32 {
    smaller(2.0 * blur, finest).unwrap_or(finest)
}

/// So many points of a picture in each direction are read for a point of the target, as in `layers.wgsl`.
pub const READ: f32 = 16.0;

/// The pictures between a picture and one whose points are `wanted` points of the canvas large, each with
/// larger points than the one before. None of them leaves out a point, also of a thin line. Of the first
/// picture `most` points of the canvas can become one without that.
pub fn steps(wanted: f32, most: f32, finest: f32) -> impl Iterator<Item = f32> {
    // The last of these is four thousand million times as large as the first, so there are always enough.
    (0..=8)
        .map(move |step| most.max(finest) * READ.powi(step))
        .take_while(move |grain| *grain < wanted)
}

/// Whether it has a size that can be drawn.
pub fn valid(place: &Place) -> bool {
    let Place {
        left,
        top,
        width,
        height,
        turn,
    } = *place;
    [left, top, width, height, turn]
        .iter()
        .all(|n| n.is_finite())
        && width > 0.0
        && height > 0.0
}

/// Whether a part of it can lie on the canvas: its own box, or when it is turned the circle around it.
pub fn seen(place: &Place, canvas: [f32; 2]) -> bool {
    let half = [place.width / 2.0, place.height / 2.0];
    let reach = match place.turn == 0.0 {
        true => half,
        false => [half[0].hypot(half[1]); 2],
    };
    let middle = [place.left + half[0], place.top + half[1]];
    (0..2).all(|side| middle[side] + reach[side] > 0.0 && middle[side] - reach[side] < canvas[side])
}

/// A shadow is made in a picture that begins and ends at multiples of so many points: one that moves or
/// grows keeps its textures then. [`blurred`] cuts off what is not seen as well, but that alone would put
/// the points of a shadow at other places than they always had.
const STEP: f32 = 64.0;

/// The part of a place of which something is seen on the canvas when it is blurred so far, and a little
/// around it. All of a place that is turned.
pub fn part(place: &Place, canvas: [f32; 2], blur: f32) -> Place {
    if place.turn != 0.0 {
        return *place;
    }
    let side = |from: f32, long: f32, canvas: f32| {
        let first = (from.max(-blur) / STEP).floor() * STEP;
        let last = ((from + long).min(canvas + blur) / STEP).ceil() * STEP;
        [first, last - first]
    };
    let [left, width] = side(place.left, place.width, canvas[0]);
    let [top, height] = side(place.top, place.height, canvas[1]);
    Place {
        left,
        top,
        width,
        height,
        turn: 0.0,
    }
}

/// Of a blurred picture only what is seen is made. It begins and ends at multiples of so many of its
/// points: a layer that moves needs new textures more seldom then.
const ROOM: f32 = 64.0;
/// So many points around it are made too, because a place between points is read from those beside it.
const BESIDE: f32 = 2.0;

/// The picture in which a layer or a shadow is blurred. All of it would have `whole` points. Only
/// `size` of them are made, from `first` on.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Blurred {
    /// How many points of the canvas one of its points is, across and down.
    pub grain: [f32; 2],
    pub first: [f32; 2],
    pub size: [f32; 2],
    pub whole: [f32; 2],
}

/// The picture for what lies in `place` and is blurred so far. One point of it is `grain` points of the
/// canvas, or more when a side would get more than `most` points. `None` when nothing of it is seen.
pub fn blurred(
    place: &Place,
    canvas: [f32; 2],
    blur: f32,
    grain: f32,
    most: f32,
) -> Option<Blurred> {
    valid(place).then_some(())?;
    let sides = [place.width, place.height];
    let reach = within(place, canvas);
    let seen = [0, 1].map(|side| {
        let [first, last] = reach[side];
        [(first - blur).max(0.0), (last + blur).min(sides[side])]
    });
    (seen.iter())
        .all(|[first, last]| first < last)
        .then_some(())?;
    // What is made beside the part that is seen has to fit too, unless all of it fits anyway.
    let part = most - 2.0 * (ROOM + BESIDE);
    let needed = [0, 1].map(|side| {
        let [first, last] = seen[side];
        ((last - first) / part).min(sides[side] / most)
    });
    let grain = needed.into_iter().fold(grain, f32::max);
    // The number of points is whole, so one is not exactly as large as wanted, nor as wide as high.
    let whole = sides.map(|side| (side / grain).ceil().max(1.0));
    let grain = [0, 1].map(|side| sides[side] / whole[side]);
    let made = [0, 1].map(|side| {
        let [first, last] = seen[side].map(|at| at / grain[side]);
        let first = ((first - BESIDE) / ROOM).floor() * ROOM;
        let last = ((last + BESIDE) / ROOM).ceil() * ROOM;
        [first.max(0.0), last.min(whole[side])]
    });
    (made.iter())
        .all(|[first, last]| first < last)
        .then_some(())?;
    Some(Blurred {
        grain,
        first: made.map(|[first, _]| first),
        size: made.map(|[first, last]| last - first),
        whole,
    })
}

/// From where to where the canvas reaches along the sides of a place, from its top left corner. Of a
/// place that is turned these are the sides before the turn.
fn within(place: &Place, [width, height]: [f32; 2]) -> [[f32; 2]; 2] {
    let (sin, cos) = place.turn.to_radians().sin_cos();
    let half = [place.width / 2.0, place.height / 2.0];
    let corners = [[0.0, 0.0], [width, 0.0], [0.0, height], [width, height]].map(|[x, y]| {
        let (x, y) = (x - place.left - half[0], y - place.top - half[1]);
        [x * cos + y * sin + half[0], y * cos - x * sin + half[1]]
    });
    [0, 1].map(|side| {
        let of = corners.map(|corner| corner[side]);
        [
            of.into_iter().fold(f32::INFINITY, f32::min),
            of.into_iter().fold(f32::NEG_INFINITY, f32::max),
        ]
    })
}

/// How many points of the canvas one point of the target is along the sides of a layer with this cosine
/// of its turn.
fn along([across, down]: [f32; 2], cos: f32) -> [f32; 2] {
    let (across, down, turned) = (across * across, down * down, cos * cos);
    [
        (down + (across - down) * turned).sqrt(),
        (across + (down - across) * turned).sqrt(),
    ]
}

impl Blurred {
    /// Where the whole of it begins and ends, in points of the part that was made.
    fn sides(&self) -> [[f32; 2]; 2] {
        [
            self.first.map(|side| -side),
            [0, 1].map(|side| self.whole[side] - self.first[side]),
        ]
    }
}

impl Raw {
    /// Shows a picture that was made of its own, in place of that. What is dark in it is clear already.
    pub fn show(&mut self, one: &Blurred) {
        self.kind = Form::Multiplied as u32;
        self.clear = [1.0, 0.0];
        [self.first, self.last] = one.sides();
        self.stored = one.size;
    }

    /// The most points of the canvas that can become one without leaving out any of the picture.
    pub fn coarsest(&self) -> f32 {
        let one = |side: usize| 2.0 * self.half[side] / (self.last[side] - self.first[side]).abs();
        READ * one(0).min(one(1))
    }

    /// Adds this light to it.
    pub fn shine(&mut self, one: &Blurred, share: f32) {
        let [first, last] = one.sides();
        self.glow = Glow {
            first,
            last,
            stored: one.size,
            share,
            ..self.glow
        };
    }
}

/// Degrees as a part of the circle, from 0 to 1.
fn round(degrees: f32) -> f32 {
    match degrees.is_finite() {
        true => degrees.rem_euclid(360.0) / 360.0,
        false => 0.0,
    }
}

/// The part of the target in which something of the layer can be, in whole points: left, top, width and
/// height. `None` when there is none.
pub fn reached(raw: &Raw, to: [f32; 4]) -> Option<[u32; 4]> {
    let [cos, sin] = raw.turn.map(f32::abs);
    // An edge covers a part of the points around it, half of one further out, along its own sides.
    let [x, y] = [0, 1].map(|side| raw.half[side] + raw.grain[side] / 2.0);
    let reach = [x * cos + y * sin, x * sin + y * cos];
    let side = |side: usize| {
        let (start, long) = (to[side], to[side + 2]);
        let scale = long / raw.canvas[side];
        let middle = start + raw.middle[side] * scale;
        // One more for what is lost by rounding.
        let reach = reach[side] * scale + 1.0;
        let first = (middle - reach).floor().max(start);
        let last = (middle + reach).ceil().min(start + long);
        (last > first).then_some([first as u32, (last - first) as u32])
    };
    let ([left, width], [top, height]) = (side(0)?, side(1)?);
    Some([left, top, width, height])
}

/// The numbers for the shader; `None` when nothing of the layer can be seen.
pub fn raw(layer: &Layer, view: &View, place: &Place) -> Option<Raw> {
    (valid(place) && layer.share > Share::NOTHING).then_some(())?;
    let look = &layer.look;
    let (kind, colour, stored, size) = match &layer.picture.0 {
        What::Colour([r, g, b]) => (COLOUR, [*r, *g, *b, 1.0], [1.0; 2], [1.0; 2]),
        What::Texture {
            stored, size, form, ..
        } => (*form as u32, [0.0; 4], *stored, *size),
    };
    let cut = &layer.cut;
    let first = [cut.left, cut.top].map(|at| at.clamp(0.0, 1.0));
    let last = [cut.right, cut.bottom].map(|at| at.clamp(0.0, 1.0));
    let has_size = |side: usize| (last[side] - first[side]).abs() > 0.0;
    (has_size(0) && has_size(1)).then_some(())?;
    let half = [place.width / 2.0, place.height / 2.0];
    let mask = match &layer.mask {
        None => Shape::WHOLE,
        Some(mask) => Shape::of(mask, half)?,
    };
    let (sin, cos) = place.turn.to_radians().sin_cos();
    let tint = |[r, g, b]: [f32; 3]| [r, g, b, 1.0];
    // Without one: it ends before it begins to do anything.
    let vignette = look.vignette.map_or([0.0, 1.0, 0.0], |one| {
        [one.from, one.to.max(one.from + 1e-3), one.share]
    });
    let clear = look
        .clear
        .filter(|one| one.from.is_finite() && one.to.is_finite());
    let clear = clear.map_or([1.0, 0.0], |one| {
        let long = one.to - one.from;
        let steep = long.abs().max(1e-3).copysign(long).recip();
        [-one.from * steep, steep]
    });
    let glow = shining(look).map_or(Glow::NONE, |one| Glow {
        from: one.from,
        knee: one.knee,
        ..Glow::NONE
    });
    let scatter = scattered(look).unwrap_or(Scatter {
        across: 0.0,
        down: 0.0,
        light: [1.0; 2],
        seed: 0,
    });
    Some(Raw {
        canvas: view.canvas,
        middle: [place.left + half[0], place.top + half[1]],
        half,
        turn: [cos, sin],
        first: [0, 1].map(|side| first[side] * size[side]),
        last: [0, 1].map(|side| last[side] * size[side]),
        stored,
        grain: along(view.grain(), cos),
        share: layer.share.number(),
        colour,
        tint: look.tint.map_or([0.0; 4], tint),
        soft: look.soft,
        vignette,
        brightness: look.brightness,
        contrast: look.contrast,
        saturation: look.saturation,
        kind,
        hue: round(look.hue),
        invert: look.invert,
        mask,
        glow,
        clear,
        scatter: [
            scatter.across,
            scatter.down,
            scatter.light[0],
            scatter.light[1],
        ],
        blend: layer.blend as u32,
        seed: scatter.seed,
        vivid: if look.vivid.is_finite() {
            look.vivid
        } else {
            1.0
        },
        rest: 0,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Cut, Picture, Vignette};
    use bytemuck::Zeroable;

    const CANVAS: [f32; 2] = [64.0, 32.0];
    const VIEW: View = View {
        canvas: CANVAS,
        to: [0.0, 0.0, 64.0, 32.0],
    };

    fn place(left: f32, top: f32, width: f32, height: f32, turn: f32) -> Place {
        Place {
            left,
            top,
            width,
            height,
            turn,
        }
    }

    #[test]
    fn only_what_reaches_into_the_canvas_is_drawn() {
        for (at, is_seen) in [
            (place(0.0, 0.0, 64.0, 32.0, 0.0), true),
            // Each side: a little in it, and exactly beside it.
            (place(-7.0, 4.0, 8.0, 8.0, 0.0), true),
            (place(-8.0, 4.0, 8.0, 8.0, 0.0), false),
            (place(63.0, 4.0, 8.0, 8.0, 0.0), true),
            (place(64.0, 4.0, 8.0, 8.0, 0.0), false),
            (place(4.0, -7.0, 8.0, 8.0, 0.0), true),
            (place(4.0, -8.0, 8.0, 8.0, 0.0), false),
            (place(4.0, 31.0, 8.0, 8.0, 0.0), true),
            (place(4.0, 32.0, 8.0, 8.0, 0.0), false),
            // Turned, a corner of it can reach further than its side: up to 11.3 from its middle.
            (place(-16.0, 4.0, 16.0, 16.0, 45.0), true),
            (place(-20.0, 4.0, 16.0, 16.0, 45.0), false),
            (place(67.0, 4.0, 16.0, 16.0, 45.0), true),
            (place(68.0, 4.0, 16.0, 16.0, 45.0), false),
        ] {
            assert_eq!(seen(&at, CANVAS), is_seen, "{at:?}");
        }
    }

    #[test]
    fn only_what_can_be_brighter_shines() {
        for (from, knee, share, shines) in [
            (0.9, 0.0, 0.1, true),
            (1.0, 0.0, 0.1, false),
            (1.1, 0.2, 0.1, true),
            (1.1, 0.1, 0.1, false),
            (1.1, -0.2, 0.1, false),
            (0.9, 0.0, 0.0, false),
            (0.9, 0.0, -1.0, false),
            (0.9, 0.0, f32::NAN, false),
            (f32::NAN, 0.0, 1.0, false),
        ] {
            let bloom = Bloom {
                from,
                knee,
                blur: 8.0,
                share,
            };
            let look = Look {
                bloom: Some(bloom),
                ..Default::default()
            };
            let found = shining(&look);
            assert_eq!(found, shines.then_some(bloom), "{from} {knee} {share}");
        }
        // Black never shines, and nothing goes less far than nowhere.
        let bloom = |from, knee, blur| {
            Some(Bloom {
                from,
                knee,
                blur,
                share: 2.0,
            })
        };
        for (said, meant) in [
            (bloom(0.2, 0.3, 8.0), bloom(0.2, 0.2, 8.0)),
            (bloom(-0.5, 0.3, 8.0), bloom(0.0, 0.0, 8.0)),
            (bloom(0.5, -0.3, -8.0), bloom(0.5, 0.0, 0.0)),
            (bloom(0.5, f32::INFINITY, 8.0), None),
            (bloom(0.5, 0.0, f32::NAN), None),
        ] {
            let look = Look {
                bloom: said,
                ..Default::default()
            };
            assert_eq!(shining(&look), meant, "{said:?}");
        }
        assert_eq!(shining(&Look::default()), None);
    }

    #[test]
    fn light_has_half_as_many_points_as_a_blur() {
        for (blur, finest, blurred, light) in [
            (48.0, 1.0, Some(4.0), 8.0),
            (6.0, 1.0, Some(1.0), 1.0),
            (6.0, 0.25, Some(0.5), 1.0),
            (0.0, 0.25, None, 0.25),
        ] {
            assert_eq!(smaller(blur, finest), blurred);
            assert_eq!(duller(blur, finest), light);
        }
    }

    #[test]
    fn no_point_of_a_picture_is_left_out() {
        let of = |width: f32, height: f32| {
            let mut raw = Raw::zeroed();
            raw.half = [width / 2.0, height / 2.0];
            // Mirrored across.
            (raw.first, raw.last) = ([640.0, 20.0], [0.0, 340.0]);
            raw.coarsest()
        };
        assert_eq!(of(640.0, 320.0), 16.0);
        assert_eq!(of(320.0, 320.0), 8.0);
        assert_eq!(of(640.0, 80.0), 4.0);
        assert_eq!(of(1280.0, 1280.0), 32.0);
    }

    #[test]
    fn light_becomes_smaller_in_steps() {
        let of = |wanted, most, finest| steps(wanted, most, finest).collect::<Vec<_>>();
        assert_eq!(of(8.0, 16.0, 1.0), []);
        assert_eq!(of(16.0, 16.0, 1.0), []);
        assert_eq!(of(17.0, 16.0, 1.0), [16.0]);
        assert_eq!(of(600.0, 2.0, 1.0), [2.0, 32.0, 512.0]);
        assert_eq!(of(20.0, 0.5, 4.0), [4.0]);
        // A layer so small that no number is left of half its size.
        assert_eq!(of(40.0, 0.0, 1.0), [1.0, 16.0]);
    }

    #[test]
    fn a_place_needs_numbers_and_a_size() {
        let (nan, far) = (f32::NAN, f32::INFINITY);
        for (at, is_valid) in [
            (place(-3.0, -4.0, 0.1, 0.1, -90.0), true),
            (place(nan, 0.0, 1.0, 1.0, 0.0), false),
            (place(0.0, far, 1.0, 1.0, 0.0), false),
            (place(0.0, 0.0, far, 1.0, 0.0), false),
            (place(0.0, 0.0, 1.0, nan, 0.0), false),
            (place(0.0, 0.0, 1.0, 1.0, nan), false),
            (place(0.0, 0.0, 0.0, 1.0, 0.0), false),
            (place(0.0, 0.0, -1.0, 1.0, 0.0), false),
            (place(0.0, 0.0, 1.0, 0.0, 0.0), false),
            (place(0.0, 0.0, 1.0, -1.0, 0.0), false),
        ] {
            assert_eq!(valid(&at), is_valid, "{at:?}");
        }
    }

    #[test]
    fn what_has_no_size_no_share_or_no_part_is_not_drawn() {
        let layer = Layer {
            picture: Picture::colour([1.0; 3]),
            ..Default::default()
        };
        let all = place(0.0, 0.0, 64.0, 32.0, 0.0);
        assert!(raw(&layer, &VIEW, &all).is_some());
        assert!(raw(&layer, &VIEW, &place(0.0, 0.0, 0.0, 32.0, 0.0)).is_none());
        let none = Layer {
            share: Share::NOTHING,
            ..layer.clone()
        };
        assert!(raw(&none, &VIEW, &all).is_none());
        for (right, bottom, is_drawn) in [
            (1.0, 1.0, true),
            (0.5, 1.0, false),
            (1.0, 0.5, false),
            // Mirrored.
            (0.4, 1.0, true),
            (1.0, 0.4, true),
            (f32::NAN, 1.0, false),
        ] {
            let cut = Cut {
                left: 0.5,
                top: 0.5,
                right,
                bottom,
            };
            let one = Layer {
                cut,
                ..layer.clone()
            };
            assert_eq!(raw(&one, &VIEW, &all).is_some(), is_drawn, "{cut:?}");
        }
        // All of it lies beside the picture, on either side.
        for [left, right] in [[1.0, 1.5], [-0.5, 0.0], [-0.5, -1.0], [2.0, 1.5]] {
            let cut = Cut {
                left,
                right,
                ..Default::default()
            };
            let none = Layer {
                cut,
                ..layer.clone()
            };
            assert!(raw(&none, &VIEW, &all).is_none(), "{cut:?}");
        }
    }

    #[test]
    fn a_mask_lies_in_points_from_the_middle_of_its_layer() {
        let half = [32.0, 16.0];
        let of = |[left, top, right, bottom]: [f32; 4], inverted| {
            let at = Cut {
                left,
                top,
                right,
                bottom,
            };
            let picture = Picture::colour([1.0; 3]);
            let mask = Mask {
                picture,
                at,
                inverted,
            };
            Shape::of(&mask, half)
        };
        let made = of([0.25, 0.5, 0.75, 0.75], false).unwrap();
        assert_eq!(made.edges, [-16.0, 0.0, 16.0, 8.0]);
        // Its one point is as wide as the half of the layer and as high as a quarter.
        assert_eq!(made.scale, [1.0 / 32.0, 1.0 / 8.0]);
        assert_eq!(made.middle, [0.5, 0.0]);
        // Mirrored, it lies at the same place.
        let made = of([0.75, 0.75, 0.25, 0.5], false).unwrap();
        assert_eq!(made.edges, [-16.0, 0.0, 16.0, 8.0]);
        assert_eq!(made.scale, [-1.0 / 32.0, -1.0 / 8.0]);
        assert_eq!(made.middle, [0.5, 1.0]);
        // What reaches to an edge of the layer has none there.
        let hair = [HAIR, HAIR, 1.0 - HAIR, 1.0 - HAIR];
        for at in [[0.0, 0.0, 1.0, 1.0], [-0.5, -1.0, 1.5, 3.0], hair] {
            let made = of(at, true).unwrap();
            assert_eq!(made.edges, [-AWAY, -AWAY, AWAY, AWAY]);
        }
        for at in [
            [0.5, 0.0, 0.5, 1.0],
            [0.0, 0.5, 1.0, 0.5],
            [f32::NAN, 0.0, 1.0, 1.0],
            [0.0, 0.0, 1.0, f32::INFINITY],
        ] {
            assert_eq!(of(at, false), None, "{at:?}");
            assert_eq!(of(at, true), Some(Shape::WHOLE), "{at:?}");
        }
    }

    #[test]
    fn only_what_a_layer_can_reach_is_copied() {
        let find = |canvas, at: &Place, to| {
            let layer = Layer {
                picture: Picture::colour([1.0; 3]),
                ..Default::default()
            };
            reached(&raw(&layer, &View { canvas, to }, at).unwrap(), to)
        };
        let all = [0.0, 0.0, 64.0, 32.0];
        // At the right half of a target, twice as large across.
        let large = [64.0, 8.0, 128.0, 32.0];
        for (at, to, wanted) in [
            // Its edge covers half a point more, and there is one more on every side.
            (place(10.0, 8.0, 16.0, 4.0, 0.0), all, Some([8, 6, 20, 8])),
            (place(10.7, 8.7, 16.0, 4.0, 0.0), all, Some([9, 7, 20, 8])),
            (place(10.7, 8.7, 16.0, 4.0, 180.0), all, Some([9, 7, 20, 8])),
            (place(10.7, 8.7, 16.0, 4.0, 90.0), all, Some([15, 1, 8, 20])),
            (
                place(10.7, 8.7, 16.0, 4.0, -90.0),
                all,
                Some([15, 1, 8, 20]),
            ),
            // A square on its corner: 12 from its middle at 24.
            (
                place(16.0, 8.0, 16.0, 16.0, 45.0),
                all,
                Some([10, 2, 28, 28]),
            ),
            // Cut at the edges of the window.
            (
                place(-9.0, -9.0, 99.0, 99.0, 0.0),
                all,
                Some([0, 0, 64, 32]),
            ),
            (
                place(-9.0, -9.0, 10.0, 10.0, 0.0),
                large,
                Some([64, 8, 4, 3]),
            ),
            (
                place(60.0, 30.0, 10.0, 10.0, 0.0),
                large,
                Some([182, 36, 10, 4]),
            ),
            (place(80.0, 8.0, 8.0, 8.0, 0.0), all, None),
            (place(66.0, 8.0, 8.0, 8.0, 0.0), all, None),
            (place(8.0, -80.0, 8.0, 8.0, 0.0), all, None),
        ] {
            assert_eq!(find(CANVAS, &at, to), wanted, "{at:?}");
        }
        // Ten times smaller down than across. The edge of what is turned is then seven points of the
        // canvas wide, across too.
        let square = place(12.0, 144.5, 40.0, 40.0, 45.0);
        assert_eq!(find([64.0, 320.0], &square, all), Some([0, 12, 64, 9]));
    }

    #[test]
    fn a_hue_is_a_part_of_the_circle() {
        for (degrees, part) in [
            (0.0, 0.0),
            (90.0, 0.25),
            (360.0, 0.0),
            (450.0, 0.25),
            (-90.0, 0.75),
            (f32::NAN, 0.0),
            (f32::INFINITY, 0.0),
        ] {
            assert_eq!(round(degrees), part, "{degrees}");
        }
        assert!((0.0..=1.0).contains(&round(1e30)));
    }

    /// The shader divides by the way between both.
    #[test]
    fn a_vignette_never_ends_before_it_begins() {
        for (to, wanted) in [(1.0, 1.0), (0.5, 0.501), (0.2, 0.501)] {
            let mut layer = Layer::default();
            layer.look.vignette = Some(Vignette {
                from: 0.5,
                to,
                share: 1.0,
            });
            let raw = raw(&layer, &VIEW, &place(0.0, 0.0, 1.0, 1.0, 0.0)).unwrap();
            assert_eq!(raw.vignette, [0.5, wanted, 1.0]);
        }
    }

    #[test]
    fn only_what_is_seen_of_a_shadow_is_made() {
        for (whole, wanted) in [
            // Much larger than the canvas on every side: the canvas, and what is blurred into it.
            (
                (-900.0, -500.0, 4000.0, 3000.0),
                (-64.0, -64.0, 192.0, 128.0),
            ),
            // Small: what is around it, as long as it moves only a little.
            ((20.0, 10.0, 8.0, 4.0), (0.0, 0.0, 64.0, 64.0)),
            ((21.0, 11.0, 9.0, 5.0), (0.0, 0.0, 64.0, 64.0)),
            ((60.0, 10.0, 8.0, 4.0), (0.0, 0.0, 128.0, 64.0)),
            ((-10.0, -70.0, 20.0, 90.0), (-64.0, -64.0, 128.0, 128.0)),
        ] {
            let of = |(left, top, width, height)| place(left, top, width, height, 0.0);
            assert_eq!(part(&of(whole), CANVAS, 12.0), of(wanted), "{whole:?}");
        }
        let turned = place(-900.0, -500.0, 4000.0, 3000.0, 1.0);
        assert_eq!(part(&turned, CANVAS, 12.0), turned);
    }

    #[test]
    fn a_far_blur_is_made_in_a_smaller_picture() {
        for (blur, finest, points) in [
            (0.0, 1.0, None),
            (-1.0, 1.0, None),
            (f32::NAN, 1.0, None),
            (f32::INFINITY, 1.0, None),
            (1.0, 1.0, Some(1.0)),
            (12.0, 1.0, Some(1.0)),
            (24.0, 1.0, Some(2.0)),
            // A point of the target is a quarter of one of the canvas.
            (1.0, 0.25, Some(0.25)),
            (6.0, 0.25, Some(0.5)),
        ] {
            assert_eq!(smaller(blur, finest), points, "{blur} {finest}");
        }
    }

    #[test]
    fn a_window_has_whole_points_and_ends_where_the_target_ends() {
        let all = [10.0, 20.0, 32.0, 8.0];
        for (to, wanted) in [
            ([0.0, 0.0, 64.0, 32.0], Some((all, [0.0, 0.0, 64.0, 32.0]))),
            // Its edges are rounded, not its size.
            ([0.4, 1.6, 64.2, 15.8], Some((all, [0.0, 2.0, 65.0, 15.0]))),
            // A quarter hangs over on the left, and a half below.
            (
                [-16.0, 16.0, 64.0, 32.0],
                Some(([18.0, 20.0, 24.0, 4.0], [0.0, 16.0, 48.0, 16.0])),
            ),
            (
                [68.0, -8.0, 64.0, 32.0],
                Some(([10.0, 22.0, 16.0, 6.0], [68.0, 0.0, 32.0, 24.0])),
            ),
            ([100.0, 0.0, 64.0, 32.0], None),
            ([-64.0, 0.0, 64.0, 32.0], None),
            ([0.0, 32.0, 64.0, 32.0], None),
            ([0.0, -32.0, 64.0, 32.0], None),
            ([0.0, 0.0, 0.4, 32.0], None),
            ([0.0, 0.0, 64.0, -1.0], None),
            ([0.0, 0.0, f32::INFINITY, 32.0], None),
            ([0.0, f32::NEG_INFINITY, 64.0, 32.0], None),
            ([0.0, 0.0, f32::NAN, 32.0], None),
        ] {
            let wanted = wanted.map(|(from, to)| Window { from, to });
            let window = Window { from: all, to };
            assert_eq!(opened(&window, [100.0, 32.0]), wanted, "{to:?}");
        }
        let to = [0.0, 0.0, 64.0, 32.0];
        for from in [
            [f32::NAN, 0.0, 8.0, 8.0],
            [0.0, f32::INFINITY, 8.0, 8.0],
            [0.0, 0.0, 0.0, 8.0],
            [0.0, 0.0, 8.0, -8.0],
            [0.0, 0.0, f32::INFINITY, 8.0],
        ] {
            let window = Window { from, to };
            assert_eq!(opened(&window, [100.0, 32.0]), None, "{from:?}");
        }
    }

    #[test]
    fn each_picture_is_bound_once() {
        assert_eq!(
            once(["a", "b", "a", "c", "b"]),
            (vec!["a", "b", "c"], vec![0, 1, 0, 2, 1])
        );
        assert_eq!(once::<u8>([]), (vec![], vec![]));
    }

    #[test]
    fn a_point_of_the_target_is_measured_along_the_sides_of_the_layer() {
        let view = View {
            canvas: [64.0, 32.0],
            to: [7.0, 9.0, 128.0, 128.0],
        };
        assert_eq!(view.grain(), [0.5, 0.25]);
        assert_eq!(view.finest(), 0.25);
        let layer = Layer {
            picture: Picture::colour([1.0; 3]),
            ..Default::default()
        };
        // At 45 degrees both are the middle of the squares.
        for (turn, wanted) in [
            (0.0, [0.5, 0.25]),
            (90.0, [0.25, 0.5]),
            (180.0, [0.5, 0.25]),
            (45.0, [0.395_284_7; 2]),
        ] {
            let place = place(0.0, 0.0, 8.0, 8.0, turn);
            let raw = raw(&layer, &view, &place).unwrap();
            for (seen, wanted) in raw.grain.iter().zip(wanted) {
                assert!((seen - wanted).abs() < 1e-5, "{turn}: {:?}", raw.grain);
            }
            assert_eq!(raw.canvas, view.canvas);
        }
    }

    #[test]
    fn only_what_is_seen_of_a_layer_is_blurred() {
        let (near, whole) = ([0.0; 2], |one: [f32; 2]| (one, one));
        for (at, blur, [grain, most], (size, all), first, points) in [
            // All of it lies on the canvas, or so near that what is left out is no step of 64.
            (
                place(4.0, 4.0, 40.0, 20.0, 0.0),
                4.0,
                [1.0, 4096.0],
                whole([40.0, 20.0]),
                near,
                [1.0, 1.0],
            ),
            (
                place(-20.0, -9.0, 40.0, 20.0, 30.0),
                4.0,
                [1.0, 4096.0],
                whole([40.0, 20.0]),
                near,
                [1.0, 1.0],
            ),
            // 300 lie before the canvas, and the blur comes from 10 of them.
            (
                place(-300.0, 0.0, 1000.0, 32.0, 0.0),
                10.0,
                [1.0, 4096.0],
                ([128.0, 32.0], [1000.0, 32.0]),
                [256.0, 0.0],
                [1.0, 1.0],
            ),
            // It ends one point before a step, and the one beside it is needed.
            (
                place(-300.0, 0.0, 1000.0, 32.0, 0.0),
                19.0,
                [1.0, 4096.0],
                ([192.0, 32.0], [1000.0, 32.0]),
                [256.0, 0.0],
                [1.0, 1.0],
            ),
            (
                place(0.0, -300.0, 64.0, 1000.0, 0.0),
                10.0,
                [1.0, 4096.0],
                ([64.0, 128.0], [64.0, 1000.0]),
                [0.0, 256.0],
                [1.0, 1.0],
            ),
            // The same one, standing on its side: what is seen of it lies along its other side.
            (
                place(-468.0, 0.0, 1000.0, 32.0, 90.0),
                10.0,
                [1.0, 4096.0],
                ([128.0, 32.0], [1000.0, 32.0]),
                [448.0, 0.0],
                [1.0, 1.0],
            ),
            // Four times as fine, and the size of a point is rounded so that they fit.
            (
                place(-300.0, 0.0, 1000.1, 32.0, 0.0),
                2.0,
                [0.25, 4096.0],
                ([320.0, 128.0], [4001.0, 128.0]),
                [1152.0, 0.0],
                [1000.1 / 4001.0, 0.25],
            ),
            // All of it has as many points as there may be, and a little more than most of it is seen.
            (
                place(0.0, 0.0, 256.0, 32.0, 0.0),
                140.0,
                [1.0, 256.0],
                ([256.0, 32.0], [256.0, 32.0]),
                near,
                [1.0, 1.0],
            ),
            // A little too large: as coarse as all of it has to be, and no coarser.
            (
                place(0.0, 0.0, 300.0, 32.0, 0.0),
                140.0,
                [1.0, 256.0],
                ([192.0, 28.0], [256.0, 28.0]),
                near,
                [300.0 / 256.0, 32.0 / 28.0],
            ),
            // What is seen would have more points than there may be: 64 and two blurs in 128.
            (
                place(-300.0, 0.0, 1000.0, 32.0, 0.0),
                96.0,
                [1.0, 260.0],
                ([192.0, 16.0], [500.0, 16.0]),
                [64.0, 0.0],
                [2.0, 2.0],
            ),
        ] {
            let wanted = Blurred {
                grain: points,
                first,
                size,
                whole: all,
            };
            assert_eq!(
                blurred(&at, CANVAS, blur, grain, most),
                Some(wanted),
                "{at:?}"
            );
        }
    }

    #[test]
    fn the_canvas_is_measured_along_the_sides_of_a_place() {
        for (turn, wanted) in [
            (0.0, [[-10.0, 54.0], [-20.0, 12.0]]),
            (90.0, [[-5.0, 27.0], [-29.0, 35.0]]),
            (45.0, [[-18.891, 48.991], [-36.719, 31.163]]),
        ] {
            let reach = within(&place(10.0, 20.0, 40.0, 10.0, turn), CANVAS);
            for (seen, wanted) in reach.iter().flatten().zip(wanted.iter().flatten()) {
                assert!((seen - wanted).abs() < 1e-3, "{turn}: {reach:?}");
            }
        }
    }

    #[test]
    fn what_lies_further_away_than_its_blur_is_not_made() {
        for (at, is_made) in [
            (place(70.0, 4.0, 100.0, 8.0, 0.0), true),
            (place(72.0, 4.0, 100.0, 8.0, 0.0), false),
            (place(4.0, -14.0, 8.0, 8.0, 0.0), true),
            (place(4.0, -18.0, 8.0, 8.0, 0.0), false),
            // The circle around it reaches the canvas, and it does not.
            (place(-60.0, -60.0, 100.0, 10.0, -45.0), false),
            (place(f32::NAN, 0.0, 8.0, 8.0, 0.0), false),
            (place(0.0, 0.0, f32::INFINITY, 8.0, 0.0), false),
        ] {
            let made = blurred(&at, CANVAS, 8.0, 1.0, 4096.0);
            assert_eq!(made.is_some(), is_made, "{at:?} {made:?}");
        }
    }

    /// The points of such a place cannot be told apart where it ends, and a card makes no texture without
    /// a size.
    #[test]
    fn a_picture_without_a_size_is_not_made() {
        let far = place(-1e9, 0.0, 1_000_000_128.0, 16.0, 0.0);
        for grain in [0.5, 10.0 / 12.0, 1.0, 3.0] {
            for at in [far, Place { turn: 90.0, ..far }] {
                let made = blurred(&at, CANVAS, 10.0, grain, 4096.0);
                let has_size = made.is_none_or(|made| made.size.iter().all(|side| *side > 0.0));
                assert!(has_size, "{at:?} {grain} {made:?}");
            }
        }
    }

    /// The shader reads it as if all of it were there.
    #[test]
    fn what_is_made_of_a_blurred_picture_stays_in_its_place() {
        let mut raw = raw(&Layer::default(), &VIEW, &place(0.0, 0.0, 1.0, 1.0, 0.0)).unwrap();
        raw.show(&Blurred {
            grain: [1.0; 2],
            first: [64.0, 0.0],
            size: [128.0, 32.0],
            whole: [1000.0, 32.0],
        });
        assert_eq!(raw.first, [-64.0, 0.0]);
        assert_eq!(raw.last, [936.0, 32.0]);
        assert_eq!(raw.stored, [128.0, 32.0]);
    }
}
