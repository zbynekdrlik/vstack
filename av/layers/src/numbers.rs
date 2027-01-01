//! What the shader is told about a layer, and what need not be drawn at all. Nothing of the card.

use crate::layer::What;
use crate::{Layer, Place, Share};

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
}

/// As in `layers.wgsl`.
pub const COLOUR: u32 = 3;
pub const SHADOW: u32 = 4;

/// How many points of the canvas one point of the blurred picture is; `None` without a blur.
pub fn smaller(blur: f32) -> Option<f32> {
    (blur > 0.0 && blur.is_finite()).then(|| (blur / FAR).max(1.0))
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
/// grows keeps its textures then.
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

/// The numbers for the shader; `None` when nothing of the layer can be seen.
pub fn raw(layer: &Layer, canvas: [f32; 2], place: &Place) -> Option<Raw> {
    (valid(place) && layer.share > Share::NOTHING).then_some(())?;
    let look = &layer.look;
    let (kind, colour, stored, size) = match &layer.picture.0 {
        What::Colour([r, g, b]) => (COLOUR, [*r, *g, *b, 1.0], [1.0; 2], [1.0; 2]),
        What::Texture {
            stored, size, form, ..
        } => (*form as u32, [0.0; 4], *stored, *size),
    };
    let cut = &layer.cut;
    let first = [cut.left.max(0.0) * size[0], cut.top.max(0.0) * size[1]];
    let last = [cut.right.min(1.0) * size[0], cut.bottom.min(1.0) * size[1]];
    (last[0] > first[0] && last[1] > first[1]).then_some(())?;
    let half = [place.width / 2.0, place.height / 2.0];
    let (sin, cos) = place.turn.to_radians().sin_cos();
    let tint = |[r, g, b]: [f32; 3]| [r, g, b, 1.0];
    // Without one: it ends before it begins to do anything.
    let vignette = look.vignette.map_or([0.0, 1.0, 0.0], |one| {
        [one.from, one.to.max(one.from + 1e-3), one.share]
    });
    Some(Raw {
        canvas,
        middle: [place.left + half[0], place.top + half[1]],
        half,
        turn: [cos, sin],
        first,
        last,
        stored,
        grain: [1.0; 2],
        share: layer.share.number(),
        colour,
        tint: look.tint.map_or([0.0; 4], tint),
        soft: look.soft,
        vignette,
        brightness: look.brightness,
        contrast: look.contrast,
        saturation: look.saturation,
        kind,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Cut, Picture, Vignette};

    const CANVAS: [f32; 2] = [64.0, 32.0];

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
        assert!(raw(&layer, CANVAS, &all).is_some());
        assert!(raw(&layer, CANVAS, &place(0.0, 0.0, 0.0, 32.0, 0.0)).is_none());
        let none = Layer {
            share: Share::NOTHING,
            ..layer.clone()
        };
        assert!(raw(&none, CANVAS, &all).is_none());
        for (right, bottom) in [(0.5, 1.0), (1.0, 0.5), (0.4, 1.0), (1.0, 0.4)] {
            let cut = Cut {
                left: 0.5,
                top: 0.5,
                right,
                bottom,
            };
            let none = Layer {
                cut,
                ..layer.clone()
            };
            assert!(raw(&none, CANVAS, &all).is_none(), "{cut:?}");
        }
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
            let raw = raw(&layer, CANVAS, &place(0.0, 0.0, 1.0, 1.0, 0.0)).unwrap();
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
        for (blur, points) in [
            (0.0, None),
            (-1.0, None),
            (f32::NAN, None),
            (f32::INFINITY, None),
            (1.0, Some(1.0)),
            (12.0, Some(1.0)),
            (24.0, Some(2.0)),
        ] {
            assert_eq!(smaller(blur), points, "{blur}");
        }
    }
}
