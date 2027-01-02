//! What the shader is told about a layer, and what need not be drawn at all. Nothing of the card.

use crate::layer::{Form, What};
use crate::{
    Apart, Bloom, Coarse, Curve, Cut, Layer, Look, Mask, MaskBy, Palette, Place, Rim, Scatter,
    Shadow, Share, Sweep, Vignette, Wave, Window,
};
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
    pub invert: [f32; 3],
    pub hue: f32,
    pub dimmed: Dimmed,
    pub mask: Shape,
    pub glow: Glow,
    /// How much is seen of what is black, and how much more of what is white.
    pub clear: [f32; 2],
    /// How far its points are scattered across and down, and between which numbers their light lies.
    pub scatter: [f32; 4],
    /// Between which numbers the part of its colour lies that a point loses by that.
    pub greyer: [f32; 2],
    pub blend: u32,
    pub seed: u32,
    pub vivid: f32,
    pub is_scattered: u32,
    /// So many colours of its palette are some; 0 is without one.
    pub colours: u32,
    /// So far it is drawn beyond its own edges, to each side.
    pub beyond: f32,
    /// So far inside of that its picture ends.
    pub within: f32,
    pub kind: u32,
    pub swept: Swept,
    pub waved: Waved,
    pub aside: Aside,
    /// Between which points of its picture it can be read.
    pub least: [f32; 2],
    pub most: [f32; 2],
    pub vibrance: f32,
    pub spills: u32,
    pub rest: [f32; 2],
    pub palette: [[f32; 4]; Palette::MOST],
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

/// The vignette of a layer as the shader reads it, in points from the middle of the layer.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
pub struct Dimmed {
    /// Where an oval begins and ends; or the power, what is taken from that, and how steep it is.
    pub numbers: [f32; 3],
    pub has_corners: u32,
    /// Its own middle, and half its size.
    pub middle: [f32; 2],
    pub half: [f32; 2],
    /// How much of the colours it takes, and how much of all four numbers.
    pub darker: f32,
    pub clearer: f32,
    pub rest: [f32; 2],
}

/// The light that goes round on a layer as the shader reads it.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
pub struct Swept {
    /// What it goes around, in points from the middle of the layer.
    pub middle: [f32; 2],
    /// Where its front edge is, in parts of the circle.
    pub angle: f32,
    /// 0 when there is no trail.
    pub power: f32,
    pub least: f32,
    pub rest: f32,
}

/// The wave of a layer as the shader reads it.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
pub struct Waved {
    /// The middle of its picture, in points from the middle of the layer, and half the size of it.
    pub middle: [f32; 2],
    pub half: [f32; 2],
    /// How far the points go, across and down.
    pub far: [f32; 2],
    /// By how much the phase grows from point to point, and what it is in the middle of the picture.
    pub steep: [f32; 2],
    pub start: f32,
    /// Its [`Curve`](crate::Curve); 0 is without one.
    pub curve: u32,
    pub goes_on: u32,
    pub rest: f32,
}

/// How far apart the colours of a layer lie as the shader reads it.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
pub struct Aside {
    /// How far to the right, in points.
    pub right: [f32; 3],
    /// Where the left side of the picture is, in points from the middle of the layer.
    pub left: f32,
    /// How wide it is; 0 is without this.
    pub wide: f32,
    pub rest: [f32; 3],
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
    /// Which of its numbers count.
    pub reads: u32,
}

/// As in `layers.wgsl`.
pub const COLOUR: u32 = 3;
pub const SHADOW: u32 = 4;
pub const NONE: u32 = 5;
/// What of a mask counts.
const BRIGHT: u32 = 0;
const FIRST: u32 = 1;
const COVER: u32 = 2;

/// After so many steps a noise begins again, as in `layers.wgsl`.
const CHANCES: f64 = 4096.0;

/// How light a colour is, as in `layers.wgsl`.
const LIGHT: [f32; 3] = [0.3, 0.59, 0.11];

impl Dimmed {
    /// Takes nothing.
    const NONE: Dimmed = Dimmed {
        numbers: [0.0, 1.0, 0.0],
        has_corners: 0,
        middle: [0.0; 2],
        half: [1.0; 2],
        darker: 0.0,
        clearer: 0.0,
        rest: [0.0; 2],
    };

    /// On a layer whose sides are so far from its middle.
    fn of(vignette: &Vignette, half: [f32; 2]) -> Dimmed {
        let Vignette {
            rim,
            at,
            share,
            clears,
        } = *vignette;
        let (numbers, has_corners) = match rim {
            Rim::Oval { from, to } => ([from, to, 0.0], false),
            Rim::Corners { power, less, steep } => ([power, less, steep], true),
        };
        // The middle of its box and half the size of that, in points, across or down.
        let along = |from: f32, to: f32, half: f32| match (to - from).abs() * half {
            // All of the layer lies outside of it.
            wide if wide < 1e-3 => [AWAY, 1.0],
            wide => [(from + to - 1.0) * half, wide],
        };
        let across = along(at.left, at.right, half[0]);
        let down = along(at.top, at.bottom, half[1]);
        let mut all = numbers.iter().chain(&across).chain(&down).chain([&share]);
        if !all.all(|one| one.is_finite()) {
            return Dimmed::NONE;
        }
        let [first, second, third] = numbers;
        let numbers = match has_corners {
            true => [first.max(0.0), second, third],
            // The shader divides by the way between both.
            false => [first, second.max(first + 1e-3), third],
        };
        let (darker, clearer) = match clears {
            true => (0.0, share),
            false => (share, 0.0),
        };
        Dimmed {
            numbers,
            has_corners: u32::from(has_corners),
            middle: [across[0], down[0]],
            half: [across[1], down[1]],
            darker,
            clearer,
            ..Dimmed::NONE
        }
    }
}

impl Swept {
    /// All of the layer is seen.
    const NONE: Swept = Swept {
        middle: [0.0; 2],
        angle: 0.0,
        power: 0.0,
        least: 0.0,
        rest: 0.0,
    };

    /// On a layer whose sides are so far from its middle.
    fn of(sweep: &Sweep, half: [f32; 2]) -> Swept {
        let Sweep {
            angle,
            power,
            least,
            middle,
        } = *sweep;
        let middle = [0, 1].map(|side| (2.0 * middle[side] - 1.0) * half[side]);
        if ![angle, power, least, middle[0], middle[1]]
            .iter()
            .all(|one| one.is_finite())
        {
            return Swept::NONE;
        }
        Swept {
            middle,
            angle: round(angle),
            power: power.max(0.0),
            least,
            ..Swept::NONE
        }
    }
}

/// The middle of a picture that lies there on a layer, and half the size of it, in points from the middle of the
/// layer, across and down. That is less than 0 when it is mirrored. `None` without a size or a number.
fn lies(at: &Cut, half: [f32; 2]) -> Option<[[f32; 2]; 2]> {
    let [across, down] = [(at.left, at.right, half[0]), (at.top, at.bottom, half[1])]
        .map(|(from, to, half)| [(from + to - 1.0) * half, (to - from) * half]);
    let has_size = |side: [f32; 2]| side[0].is_finite() && side[1].is_normal();
    let fits = has_size(across) && has_size(down);
    fits.then_some([[across[0], down[0]], [across[1], down[1]]])
}

impl Waved {
    const NONE: Waved = Waved {
        middle: [0.0; 2],
        half: [1.0; 2],
        far: [0.0; 2],
        steep: [0.0; 2],
        start: 0.0,
        curve: 0,
        goes_on: 1,
        rest: 0.0,
    };

    /// On a layer whose sides are so far from its middle.
    fn of(wave: &Wave, layer: [f32; 2]) -> Option<Waved> {
        let Wave {
            curve,
            angle,
            high,
            steep,
            along,
            ..
        } = *wave;
        let [middle, half] = lies(&wave.at, layer)?;
        let (sin, cos) = angle.to_radians().sin_cos();
        // So that it is exact after days as well.
        let round = match curve {
            Curve::Sine => std::f64::consts::TAU,
            Curve::Steps | Curve::Saw | Curve::Triangle => 1.0,
            Curve::Noise => CHANCES,
        };
        let start = steep * (cos - sin + high * sin * cos) / 2.0;
        let waved = Waved {
            middle,
            half,
            far: [cos * high * 2.0 * half[0], sin * high * 2.0 * half[1]],
            steep: [
                -sin * steep / (2.0 * half[0]),
                -cos * steep / (2.0 * half[1]),
            ],
            start: along.rem_euclid(round) as f32 + start,
            curve: curve as u32,
            goes_on: u32::from(wave.goes_on),
            ..Waved::NONE
        };
        let mut numbers = waved.far.iter().chain(&waved.steep).chain([&waved.start]);
        (high != 0.0 && numbers.all(|one| one.is_finite())).then_some(waved)
    }
}

impl Aside {
    const NONE: Aside = Aside {
        right: [0.0; 3],
        left: 0.0,
        wide: 0.0,
        rest: [0.0; 3],
    };

    /// On a layer whose sides are so far from its middle.
    fn of(apart: &Apart, layer: [f32; 2]) -> Option<Aside> {
        let [[middle, _], [half, _]] = lies(&apart.at, layer)?;
        let right = apart.right.map(|right| right * 2.0 * half);
        right.iter().all(|one| one.is_finite()).then_some(Aside {
            right,
            left: middle - half,
            wide: 2.0 * half,
            ..Aside::NONE
        })
    }
}

/// So far beside what is seen of a layer of this size its points are needed too, because others can take them.
pub fn reach(look: &Look, [width, height]: [f32; 2]) -> f32 {
    let half = [width / 2.0, height / 2.0];
    let scattered = scattered(look).map_or(0.0, |one| one.across.max(one.down));
    let waved = (look.wave.as_ref()).and_then(|one| Waved::of(one, half));
    // A sine goes the furthest: from -3/4 of that to 1/4.
    let waved = waved.map_or(0.0, |one| 0.75 * one.far[0].abs().max(one.far[1].abs()));
    // They can come in from the other side.
    let aside = (look.apart.as_ref()).and_then(|one| Aside::of(one, half));
    scattered + waved + aside.map_or(0.0, |_| width)
}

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
        reads: BRIGHT,
    };

    /// On a layer with these halves of its sides; `None` when it leaves nothing of it.
    fn of(mask: &Mask, half: [f32; 2]) -> Option<Shape> {
        let (kind, light, stored, size, reads) = match &mask.picture.0 {
            What::Colour(rgb) => {
                let light = match mask.by {
                    MaskBy::Light => (0..3).map(|i| rgb[i] * LIGHT[i]).sum(),
                    MaskBy::Cover => 1.0_f32,
                };
                (COLOUR, light.clamp(0.0, 1.0), [1.0; 2], [1.0; 2], BRIGHT)
            }
            What::Texture {
                stored,
                size,
                form,
                grey,
                ..
            } => {
                let reads = match mask.by {
                    MaskBy::Cover => COVER,
                    MaskBy::Light if *grey => FIRST,
                    MaskBy::Light => BRIGHT,
                };
                (*form as u32, 1.0, *stored, *size, reads)
            }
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
            reads,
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
    are_numbers.then_some(())?;
    let step = step.max(1.0);
    // A number that was reckoned is rarely exact.
    let count = [across, down].map(|far| (far / step + 1e-3).floor().clamp(0.0, MANY));
    let wide = count.map(|count| count * width.max(0.0));
    let count = [0, 1].map(|side| count[side].min((wide[side] * LAST).floor()));
    (count != [0.0; 2]).then_some(Grid { step, count, wide })
}

/// A place that is larger by so much on each side, around the same middle.
pub fn around(place: &Place, far: f32) -> Place {
    Place {
        left: place.left - far,
        top: place.top - far,
        width: place.width + 2.0 * far,
        height: place.height + 2.0 * far,
        turn: place.turn,
    }
}

/// A shadow of which something can be drawn.
pub fn falling(shadow: Option<Shadow>) -> Option<Shadow> {
    let Shadow {
        right,
        down,
        blur,
        colour,
        ..
    } = shadow?;
    let mut numbers = [right, down, blur].into_iter().chain(colour);
    let are_numbers = numbers.all(f32::is_finite);
    shadow.filter(|_| are_numbers).map(|one| Shadow {
        blur: blur.max(0.0),
        ..one
    })
}

/// A shadow as a layer with this turn has it along its own sides, in degrees.
pub fn along_sides(shadow: &Shadow, turn: f32) -> Shadow {
    let (sin, cos) = turn.to_radians().sin_cos();
    Shadow {
        right: shadow.right * cos + shadow.down * sin,
        down: shadow.down * cos - shadow.right * sin,
        ..*shadow
    }
}

/// How the points of this look are scattered, when they are.
pub fn scattered(look: &Look) -> Option<Scatter> {
    let Scatter {
        across,
        down,
        grey,
        light,
        seed,
    } = look.scatter?;
    let are_numbers = [[across, down], grey, light]
        .as_flattened()
        .iter()
        .all(|n| n.is_finite());
    are_numbers.then_some(Scatter {
        across: across.max(0.0),
        down: down.max(0.0),
        grey: grey.map(|grey| grey.clamp(0.0, 1.0)),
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
    /// Is drawn so far beyond its edges, to each side. Its picture still ends at them.
    pub fn spill(&mut self, beyond: f32) {
        self.half = self.half.map(|half| half + beyond);
        self.beyond = beyond;
        self.within = beyond;
    }

    /// Shows a picture that was made of its own, in place of that, over all that is drawn. What is dark in it is
    /// clear already.
    pub fn show(&mut self, one: &Blurred) {
        self.within = 0.0;
        self.kind = Form::Drawn as u32;
        self.clear = [1.0, 0.0];
        [self.first, self.last] = one.sides();
        [self.least, self.most] = one.sides();
        self.stored = one.size;
    }

    /// Whether its points come from elsewhere in its picture, so that it needs the program for that.
    pub fn moves(&self) -> bool {
        self.waved.curve != 0 || self.aside.wide != 0.0
    }

    /// The most points of the canvas that can become one without leaving out any of the picture.
    pub fn coarsest(&self) -> f32 {
        let one = |side: usize| {
            let half = self.half[side] - self.within;
            2.0 * half / (self.last[side] - self.first[side]).abs()
        };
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
    let four = |[r, g, b]: [f32; 3]| [r, g, b, 1.0];
    let (colours, palette) =
        (look.palette).map_or((0, [[0.0; 3]; _]), |one| (one.count, one.colours));
    let dimmed = (look.vignette.as_ref()).map_or(Dimmed::NONE, |one| Dimmed::of(one, half));
    let swept = (look.sweep.as_ref()).map_or(Swept::NONE, |one| Swept::of(one, half));
    let waved = (look.wave.as_ref()).and_then(|one| Waved::of(one, half));
    let aside = (look.apart.as_ref()).and_then(|one| Aside::of(one, half));
    let first = [0, 1].map(|side| first[side] * size[side]);
    let last = [0, 1].map(|side| last[side] * size[side]);
    // What lies beside the part that is shown can be moved into it, but nothing from beside the whole picture.
    let wholes = [
        waved.and(look.wave).map(|one| one.at),
        aside.and(look.apart).map(|one| one.at),
    ];
    let whole = wholes.into_iter().flatten().next().unwrap_or_default();
    let read = |at: [f32; 2]| {
        let way = |side: usize| first[side] + at[side] * (last[side] - first[side]);
        [0, 1].map(|side| way(side).clamp(0.0, size[side]))
    };
    let (least, most) = match whole == Cut::default() {
        true => (first, last),
        false => (
            read([whole.left, whole.top]),
            read([whole.right, whole.bottom]),
        ),
    };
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
    let is_scattered = scattered(look).is_some();
    let scatter = scattered(look).unwrap_or(Scatter {
        across: 0.0,
        down: 0.0,
        grey: [0.0; 2],
        light: [1.0; 2],
        seed: 0,
    });
    Some(Raw {
        canvas: view.canvas,
        middle: [place.left + half[0], place.top + half[1]],
        half,
        turn: [cos, sin],
        first,
        last,
        stored,
        grain: along(view.grain(), cos),
        share: layer.share.number(),
        colour,
        tint: look.tint.map_or([0.0; 4], four),
        soft: look.soft,
        dimmed,
        brightness: look.brightness,
        contrast: look.contrast,
        saturation: look.saturation,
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
        greyer: scatter.grey,
        blend: layer.blend as u32,
        seed: scatter.seed,
        vivid: if look.vivid.is_finite() {
            look.vivid
        } else {
            1.0
        },
        is_scattered: u32::from(is_scattered),
        colours: colours as u32,
        beyond: 0.0,
        within: 0.0,
        kind,
        swept,
        waved: waved.unwrap_or(Waved::NONE),
        aside: aside.unwrap_or(Aside::NONE),
        least,
        most,
        vibrance: if look.vibrance.is_finite() {
            look.vibrance.clamp(-1.0, 1.0)
        } else {
            0.0
        },
        spills: u32::from(look.spills),
        rest: [0.0; 2],
        palette: palette.map(four),
    })
}

#[cfg(test)]
mod tests;
