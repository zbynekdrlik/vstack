//! A second picture that says where a layer is seen, and pictures that are mirrored.

use super::*;
use layers::{Mask, MaskBy};

const WHOLE: Cut = Cut {
    left: 0.0,
    top: 0.0,
    right: 1.0,
    bottom: 1.0,
};

fn masked(layer: Layer, picture: Picture, at: Cut, inverted: bool) -> Layer {
    let mask = Some(Mask {
        picture,
        at,
        by: MaskBy::Light,
        inverted,
    });
    Layer { mask, ..layer }
}

/// The same mask, but only what its picture covers counts.
fn by_cover(mut layer: Layer) -> Layer {
    layer.mask.as_mut().unwrap().by = MaskBy::Cover;
    layer
}

#[test]
fn a_layer_is_seen_where_its_mask_is_bright_and_covers() {
    let card = card();
    let card = card.as_ref().unwrap();
    let grey = [102, 102, 102, 255];
    // Half of a white point, once multiplied and once not.
    for (form, of, seen) in [
        (Form::Opaque, WHITE, 255),
        (Form::Opaque, BLACK, 0),
        (Form::Opaque, grey, 102),
        (Form::Opaque, [255, 255, 255, 0], 255),
        (Form::Opaque, RED, 77),
        (Form::Opaque, GREEN, 150),
        (Form::Opaque, BLUE, 28),
        (Form::Multiplied, [128; 4], 128),
        (Form::Multiplied, [0, 0, 0, 255], 0),
        (Form::Straight, [255, 255, 255, 128], 128),
        (Form::Straight, [102, 102, 102, 128], 51),
        (Form::Straight, [255, 255, 255, 0], 0),
    ] {
        let mask = || card.picture([4, 4], form, |_, _| of);
        for (inverted, seen) in [(false, seen), (true, 255 - seen)] {
            let layers = [masked(flat(WHITE), mask(), WHOLE, inverted)];
            let drawn = card.draw(Ground::Nothing, &layers);
            drawn.is(20, 10, [seen; 4]);
            drawn.is(0, 0, [seen; 4]);
        }
    }
    // One with red alone is a picture in grey.
    for (light, seen) in [(0, 0), (102, 102), (255, 255)] {
        let layers = [masked(flat(WHITE), single(card, light), WHOLE, false)];
        card.draw(Ground::Nothing, &layers).is(20, 10, [seen; 4]);
    }
    // Brighter than white is white: the layer never covers more than all.
    for (brighter, seen) in [(0x4000, 255), (0x3800, 128), (0xbc00, 0)] {
        let usage = TextureUsages::TEXTURE_BINDING | TextureUsages::COPY_DST;
        let texture = card.texture([1, 1], TextureFormat::R16Float, usage);
        let (to, size) = (texture.as_image_copy(), texture.size());
        let number = u16::to_le_bytes(brighter);
        (card.queue).write_texture(to, &number, Default::default(), size);
        let mask = Picture::new(&texture, [1, 1], Form::Opaque).unwrap();
        let layers = [masked(flat(WHITE), mask, WHOLE, false)];
        card.draw(Ground::Nothing, &layers).is(20, 10, [seen; 4]);
        let half = Layer {
            share: Share::of(1, 2),
            ..layers[0].clone()
        };
        let seen = (f32::from(seen) / 2.0).round() as u8;
        card.draw(Ground::Nothing, &[half]).is(20, 10, [seen; 4]);
    }
    // A colour can be one too.
    for (inverted, seen) in [(false, 102), (true, 153)] {
        let layers = [masked(flat(WHITE), colour(grey), WHOLE, inverted)];
        card.draw(Ground::Nothing, &layers).is(20, 10, [seen; 4]);
    }
}

/// A dark logo leaves as much as a bright one.
#[test]
fn a_mask_can_count_by_what_its_picture_covers() {
    let card = card();
    let card = card.as_ref().unwrap();
    for (form, of, seen) in [
        (Form::Straight, [0, 0, 0, 255], 255),
        (Form::Straight, [0, 0, 0, 102], 102),
        (Form::Straight, [255, 255, 255, 102], 102),
        (Form::Straight, [255, 255, 255, 0], 0),
        (Form::Multiplied, [0, 0, 0, 102], 102),
        (Form::Multiplied, [102; 4], 102),
        (Form::Drawn, [255, 0, 0, 102], 102),
        // It covers everywhere, whatever is stored there.
        (Form::Opaque, [0, 0, 0, 0], 255),
    ] {
        let mask = || card.picture([4, 4], form, |_, _| of);
        for (inverted, seen) in [(false, seen), (true, 255 - seen)] {
            let layers = [by_cover(masked(flat(WHITE), mask(), WHOLE, inverted))];
            let drawn = card.draw(Ground::Nothing, &layers);
            drawn.is(20, 10, [seen; 4]);
            drawn.is(0, 0, [seen; 4]);
        }
    }
    // So do a picture in grey and a colour.
    for mask in [single(card, 0), colour(BLACK)] {
        for (inverted, seen) in [(false, 255), (true, 0)] {
            let layers = [by_cover(masked(flat(WHITE), mask.clone(), WHOLE, inverted))];
            card.draw(Ground::Nothing, &layers).is(20, 10, [seen; 4]);
        }
    }
    // Half of it is clear, and beside it there is nothing.
    let mask = card.picture([4, 4], Form::Straight, |x, _| {
        [0, 0, 0, 255 * u8::from(x > 1)]
    });
    let at = Cut {
        left: 0.0,
        top: 0.0,
        right: 1.0,
        bottom: 0.5,
    };
    for (inverted, seen) in [(false, [0, 255, 0, 0]), (true, [255, 0, 255, 255])] {
        let layers = [by_cover(masked(flat(WHITE), mask.clone(), at, inverted))];
        let drawn = card.draw(Ground::Nothing, &layers);
        for ((x, y), seen) in [(8, 8), (56, 8), (8, 24), (56, 24)].into_iter().zip(seen) {
            drawn.is(x, y, [seen; 4]);
        }
    }
}

/// A texture that has only one number for each point, all of them the same.
fn single(card: &Card, light: u8) -> Picture {
    let usage = TextureUsages::TEXTURE_BINDING | TextureUsages::COPY_DST;
    let texture = card.texture([4, 4], TextureFormat::R8Unorm, usage);
    let layout = wgpu::TexelCopyBufferLayout {
        offset: 0,
        bytes_per_row: Some(4),
        rows_per_image: None,
    };
    card.queue.write_texture(
        texture.as_image_copy(),
        &[light; 16],
        layout,
        texture.size(),
    );
    Picture::new(&texture, [4, 4], Form::Opaque).unwrap()
}

/// The left half of what is stored is the picture, and only its first point is white.
fn first(card: &Card) -> Picture {
    card.stored([4, 1], [2, 1], Form::Opaque, |x, _| match x {
        0 => WHITE,
        1 => BLACK,
        _ => WHITE,
    })
}

#[test]
fn a_mask_lies_where_it_says() {
    let card = card();
    let card = card.as_ref().unwrap();
    // The layer goes from 16 to 48 and from 8 to 24.
    let one = || layer(colour(RED), place(16.0, 8.0, 32.0, 16.0));
    for (at, [left, top, right, bottom]) in [
        (WHOLE, [16, 8, 32, 24]),
        // In it: nothing is seen beside it.
        (
            Cut {
                left: 0.25,
                right: 0.75,
                top: 0.25,
                bottom: 0.5,
            },
            [24, 12, 32, 16],
        ),
        // Twice as large as the layer: the white half of it is all that is seen.
        (
            Cut {
                left: -0.5,
                right: 1.5,
                top: -0.5,
                bottom: 1.5,
            },
            [16, 8, 32, 24],
        ),
        (
            Cut {
                left: 0.5,
                right: 2.5,
                top: 0.0,
                bottom: 1.0,
            },
            [32, 8, 48, 24],
        ),
        // Mirrored.
        (
            Cut {
                left: 1.0,
                right: 0.0,
                top: 1.0,
                bottom: 0.0,
            },
            [32, 8, 48, 24],
        ),
    ] {
        // A point of the mask is large here, so the line between its two points is soft.
        let hard = card.picture([64, 2], Form::Opaque, |x, _| match x < 32 {
            true => WHITE,
            false => BLACK,
        });
        let seen = card.draw(Ground::Black, &[masked(one(), hard, at, false)]);
        for (x, y, inside) in [
            (left, top, true),
            (left, bottom - 1, true),
            (right - 1, top, true),
            (right, top, false),
            (right, bottom - 1, false),
        ] {
            seen.is(x, y, if inside { RED } else { BLACK });
        }
        for (x, y) in [(left - 1, top), (left, top - 1), (left, bottom)] {
            seen.is(x, y, BLACK);
        }
    }
}

#[test]
fn what_is_beside_an_inverted_mask_is_seen() {
    let card = card();
    let card = card.as_ref().unwrap();
    let at = Cut {
        left: 0.25,
        right: 0.5,
        top: 0.25,
        bottom: 0.75,
    };
    let hole = masked(flat(RED), colour(WHITE), at, true);
    let seen = card.draw(Ground::Black, &[hole]);
    for y in 0..32 {
        for x in 0..64 {
            let gone = (16..32).contains(&x) && (8..24).contains(&y);
            seen.is(x, y, if gone { BLACK } else { RED });
        }
    }
}

/// An edge that lies between two points of the target covers its part of them, but only once: where it
/// is that of the layer too, the layer has it already.
#[test]
fn the_edges_of_a_mask_are_smooth() {
    let card = card();
    let card = card.as_ref().unwrap();
    let one = || layer(colour(WHITE), place(8.25, 8.0, 16.0, 16.0));
    let whole = card.draw(Ground::Black, &[masked(one(), colour(WHITE), WHOLE, false)]);
    let plain = card.draw(Ground::Black, &[one()]);
    assert_eq!(whole.0, plain.0);
    // A side that was reckoned can miss the edge by a hair.
    let nearly = Cut {
        left: 1e-7,
        right: 1.0 - 1e-7,
        ..WHOLE
    };
    let layers = [masked(one(), colour(WHITE), nearly, false)];
    assert_eq!(card.draw(Ground::Black, &layers).0, plain.0);
    let at = Cut {
        right: 0.5,
        ..WHOLE
    };
    let seen = card.draw(Ground::Black, &[masked(one(), colour(WHITE), at, false)]);
    seen.is(8, 12, [191, 191, 191, 255]);
    seen.is(15, 12, WHITE);
    seen.is(16, 12, [64, 64, 64, 255]);
    seen.is(17, 12, BLACK);
}

#[test]
fn what_is_stored_beside_a_mask_is_never_seen() {
    let card = card();
    let card = card.as_ref().unwrap();
    let all = masked(flat(WHITE), first(card), WHOLE, false);
    let seen = card.draw(Ground::Black, &[all]);
    for x in 48..64 {
        seen.is(x, 10, BLACK);
    }
    seen.is(15, 10, WHITE);
}

/// One line of eight is white, as the mask of a layer and as its picture. Each is shown eight times
/// smaller, also mirrored.
#[test]
fn what_is_shown_small_does_not_flicker() {
    let card = card();
    let card = card.as_ref().unwrap();
    let mirrored = Cut {
        left: 1.0,
        top: 1.0,
        right: 0.0,
        bottom: 0.0,
    };
    for (upright, cut) in [
        (true, WHOLE),
        (true, mirrored),
        (false, WHOLE),
        (false, mirrored),
    ] {
        let lines = card.picture([512, 256], Form::Opaque, |x, y| {
            let at = if upright { x } else { y };
            if at % 8 == 0 { WHITE } else { BLACK }
        });
        let picture = Layer {
            cut,
            ..layer(lines.clone(), ALL)
        };
        for one in [picture, masked(flat(WHITE), lines, cut, false)] {
            let seen = card.draw(Ground::Black, &[one]);
            for (x, y) in [(0, 0), (20, 10), (63, 31)] {
                seen.is(x, y, [32, 32, 32, 255]);
            }
        }
    }
}

#[test]
fn a_mask_turns_with_its_layer() {
    let card = card();
    let card = card.as_ref().unwrap();
    let left = Cut {
        right: 0.5,
        ..WHOLE
    };
    let turned = Place {
        turn: 90.0,
        ..place(24.0, 8.0, 16.0, 16.0)
    };
    // With the clock: what was left is at the top.
    let one = masked(layer(colour(RED), turned), colour(WHITE), left, false);
    card.draw(Ground::Black, &[one])
        .is_only([24, 8, 40, 16], RED);
}

#[test]
fn a_shadow_has_the_shape_that_the_mask_leaves() {
    let card = card();
    let card = card.as_ref().unwrap();
    let look = Look {
        shadow: Some(Shadow {
            right: 32.0,
            down: 8.0,
            blur: 0.0,
            colour: [0.0, 0.0, 1.0],
            share: Share::WHOLE,
        }),
        ..Default::default()
    };
    let one = Layer {
        look,
        ..layer(colour(RED), place(8.0, 8.0, 16.0, 16.0))
    };
    let at = Cut {
        left: 0.5,
        bottom: 0.5,
        ..WHOLE
    };
    let seen = card.draw(Ground::Black, &[masked(one, colour(WHITE), at, false)]);
    for y in 0..32 {
        for x in 0..64 {
            let within = |left, top| (left..left + 8).contains(&x) && (top..top + 8).contains(&y);
            let wanted = match (within(16, 8), within(48, 16)) {
                (true, _) => RED,
                (_, true) => BLUE,
                _ => BLACK,
            };
            seen.is(x, y, wanted);
        }
    }
}

/// A grey mask leaves as much of the shadow as of the layer, and not less.
#[test]
fn a_shadow_is_masked_once() {
    let card = card();
    let card = card.as_ref().unwrap();
    for blur in [0.0, 3.0] {
        let look = Look {
            shadow: shadow(blur, [1.0; 3]).map(|one| Shadow { right: 32.0, ..one }),
            ..Default::default()
        };
        let one = Layer {
            look,
            ..layer(colour(WHITE), place(0.0, 0.0, 32.0, 32.0))
        };
        let layers = [masked(one, single(card, 102), WHOLE, false)];
        let seen = card.draw(Ground::Nothing, &layers);
        seen.is(16, 16, [102; 4]);
        seen.is(48, 16, [102; 4]);
    }
}

#[test]
fn a_blur_stays_inside_of_the_mask() {
    let card = card();
    let card = card.as_ref().unwrap();
    let picture = card.picture([64, 32], Form::Opaque, |_, _| RED);
    let look = Look {
        blur: 4.0,
        ..Default::default()
    };
    let one = Layer {
        look,
        ..layer(picture, ALL)
    };
    let at = Cut {
        left: 0.25,
        right: 0.5,
        top: 0.25,
        bottom: 0.75,
    };
    card.draw(Ground::Black, &[masked(one, colour(WHITE), at, false)])
        .is_only([16, 8, 32, 24], RED);
}

/// Two layers with the same picture and other masks.
#[test]
fn every_layer_has_its_own_mask() {
    let card = card();
    let card = card.as_ref().unwrap();
    let picture = card.picture([8, 8], Form::Opaque, |_, _| RED);
    let mask = |of| card.picture([2, 2], Form::Opaque, move |_, _| of);
    let one = |left, of| {
        let at = place(left, 0.0, 16.0, 32.0);
        masked(layer(picture.clone(), at), mask(of), WHOLE, false)
    };
    let plain = layer(picture.clone(), place(32.0, 0.0, 16.0, 32.0));
    let seen = card.draw(Ground::Black, &[one(0.0, BLACK), one(16.0, WHITE), plain]);
    seen.is_only([16, 0, 48, 32], RED);
}

#[test]
fn a_mask_without_a_size_leaves_nothing_and_an_inverted_one_all() {
    let card = card();
    let card = card.as_ref().unwrap();
    for at in [
        Cut {
            left: 0.5,
            right: 0.5,
            ..WHOLE
        },
        Cut {
            top: f32::NAN,
            ..WHOLE
        },
    ] {
        let one = |inverted| masked(flat(RED), colour(WHITE), at, inverted);
        card.draw(Ground::Black, &[one(false)]).is_only([0; 4], RED);
        card.draw(Ground::Black, &[one(true)])
            .is_only([0, 0, 64, 32], RED);
    }
}

/// Red, green, blue and white from left to right and from top to bottom.
#[test]
fn a_cut_from_right_to_left_mirrors_the_picture() {
    let card = card();
    let card = card.as_ref().unwrap();
    let picture = card.picture([64, 32], Form::Opaque, |x, y| match (x < 32, y < 16) {
        (true, true) => RED,
        (false, true) => GREEN,
        (true, false) => BLUE,
        (false, false) => WHITE,
    });
    let across = Cut {
        left: 1.0,
        right: 0.0,
        ..WHOLE
    };
    let down = Cut {
        top: 1.0,
        bottom: 0.0,
        ..WHOLE
    };
    let both = Cut {
        left: 1.0,
        right: 0.0,
        ..down
    };
    // The right half, mirrored.
    let part = Cut {
        left: 1.0,
        right: 0.5,
        ..WHOLE
    };
    for blur in [0.0, 2.0] {
        for (cut, wanted) in [
            (WHOLE, [RED, GREEN, BLUE, WHITE]),
            (across, [GREEN, RED, WHITE, BLUE]),
            (down, [BLUE, WHITE, RED, GREEN]),
            (both, [WHITE, BLUE, GREEN, RED]),
            (part, [GREEN, GREEN, WHITE, WHITE]),
        ] {
            let look = Look {
                blur,
                ..Default::default()
            };
            let one = Layer {
                cut,
                look,
                ..layer(picture.clone(), ALL)
            };
            let seen = card.draw(Ground::Black, &[one]);
            let corners = [(0, 0), (63, 0), (0, 31), (63, 31)];
            for ((x, y), wanted) in corners.into_iter().zip(wanted) {
                seen.is(x, y, wanted);
            }
            if blur == 0.0 {
                seen.is(31, 15, wanted[0]);
                seen.is(32, 16, wanted[3]);
            }
        }
    }
}
