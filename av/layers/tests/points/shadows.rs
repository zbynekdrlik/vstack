//! A second shadow: that of a layer together with its first one.

use super::*;
use layers::{Mask, MaskBy};

fn fall(right: f32, down: f32, blur: f32, of: [u8; 4], share: Share) -> Option<Shadow> {
    let [r, g, b, _] = of.map(|part| f32::from(part) / 255.0);
    Some(Shadow {
        right,
        down,
        blur,
        colour: [r, g, b],
        share,
    })
}

#[test]
fn a_second_shadow_lies_under_both() {
    let card = card();
    let card = card.as_ref().unwrap();
    let look = Look {
        shadow: fall(8.0, 0.0, 0.0, GREEN, Share::WHOLE),
        second_shadow: fall(2.0, 10.0, 0.0, BLUE, Share::WHOLE),
        ..Default::default()
    };
    let one = Layer {
        look,
        ..layer(colour(RED), place(20.0, 4.0, 12.0, 8.0))
    };
    let seen = card.draw(Ground::Black, &[one]);
    for y in 0..32 {
        for x in 0..64 {
            let within =
                |left, top, right, bottom| (left..right).contains(&x) && (top..bottom).contains(&y);
            let wanted = if within(20, 4, 32, 12) {
                RED
            } else if within(28, 4, 40, 12) {
                GREEN
            } else if within(22, 14, 42, 22) {
                BLUE
            } else {
                BLACK
            };
            seen.is(x, y, wanted);
        }
    }
}

/// As if the layer and its first shadow were drawn into a picture, and that had a shadow.
#[test]
fn a_second_shadow_is_that_of_the_layer_with_its_first_one() {
    let card = card();
    let card = card.as_ref().unwrap();
    let picture = card.picture([16, 12], Form::Straight, |x, y| match (x / 4 + y / 4) % 3 {
        0 => [255, 0, 0, 255],
        1 => [255, 255, 255, 120],
        _ => [0, 0, 0, 0],
    });
    let firsts = [
        fall(4.0, -3.0, 2.0, GREEN, Share::of(2, 3)),
        fall(0.0, 0.0, 6.0, GREEN, Share::WHOLE),
    ];
    let second = fall(-5.0, 4.0, 4.0, BLUE, Share::of(4, 5));
    let plain = Look::default();
    let soft = Look {
        soft: [3.0, 0.0, 5.0, 2.0],
        ..plain
    };
    let clear = Look {
        clear: Some(Clear { from: 0.0, to: 0.6 }),
        ..plain
    };
    let round = Look {
        vignette: Some(Vignette {
            rim: Rim::Oval { from: 0.4, to: 1.0 },
            at: Cut::default(),
            share: 1.0,
            clears: true,
        }),
        ..plain
    };
    let mask = Mask {
        picture: colour(WHITE),
        at: Cut {
            left: 0.3,
            ..Cut::default()
        },
        by: MaskBy::Light,
        inverted: false,
    };
    for (what, look, mask) in [
        ("plain", plain, None),
        ("soft", soft, None),
        ("clear", clear, None),
        ("round", round, None),
        ("masked", plain, Some(mask)),
    ] {
        let ways = [(0.0, 1.0), (40.0, 1.0), (-130.0, 1.0), (0.0, 1.5)];
        for ((turn, times), first) in ways
            .into_iter()
            .flat_map(|way| firsts.map(|one| (way, one)))
        {
            if what == "clear" && turn != 0.0 {
                // Turned, its points are mixed before they become clear in one of the two and not in the other.
                continue;
            }
            let at = place(22.0, 9.0, 16.0 * times, 12.0 * times);
            let one = |second_shadow| Layer {
                look: Look {
                    shadow: first,
                    second_shadow,
                    ..look
                },
                mask: mask.clone(),
                ..layer(picture.clone(), Place { turn, ..at })
            };
            let both = card.draw(Ground::Nothing, &[one(None)]);
            let both = card.picture(CANVAS, Form::Multiplied, |x, y| both.at(x, y));
            let look = Look {
                shadow: second,
                ..plain
            };
            let wanted = card.draw(
                Ground::Nothing,
                &[Layer {
                    look,
                    ..layer(both, ALL)
                }],
            );
            let seen = card.draw(Ground::Nothing, &[one(second)]);
            let (far, at) = windows::apart(&seen, &wanted);
            assert!(far <= 3, "{what}, turned by {turn}: {far} apart at {at}");
        }
    }
}

#[test]
fn a_second_shadow_without_a_first_one_is_a_shadow() {
    let card = card();
    let card = card.as_ref().unwrap();
    let turned = Place {
        turn: 30.0,
        ..place(20.0, 8.0, 12.0, 8.0)
    };
    let with = |shadow, second_shadow| {
        let look = Look {
            shadow,
            second_shadow,
            ..Default::default()
        };
        let one = Layer {
            look,
            share: Share::of(1, 2),
            ..layer(colour(RED), turned)
        };
        card.draw(Ground::Nothing, &[one]).0
    };
    for blur in [3.0, -3.0] {
        let one = fall(5.0, 6.0, blur, GREEN, Share::of(1, 2));
        assert!(with(None, one) == with(one, None));
        assert!(with(None, one) != with(None, None));
    }
}

/// It is not there, but what else belongs to the layer is.
#[test]
fn a_shadow_without_numbers_takes_nothing_with_it() {
    let card = card();
    let card = card.as_ref().unwrap();
    let with = |shadow, second_shadow| {
        let look = Look {
            shadow,
            second_shadow,
            ..Default::default()
        };
        let one = Layer {
            look,
            ..layer(colour(RED), place(8.0, 8.0, 12.0, 12.0))
        };
        card.draw(Ground::Nothing, &[one])
    };
    let good = fall(20.0, 0.0, 2.0, BLUE, Share::WHOLE);
    let (without, alone) = (with(None, good), with(None, None));
    without.is(34, 14, BLUE);
    for (right, down, blur) in [
        (f32::NAN, 0.0, 1.0),
        (0.0, f32::INFINITY, 1.0),
        (0.0, 0.0, f32::INFINITY),
        (4.0, 4.0, f32::NAN),
    ] {
        let wrong = fall(right, down, blur, GREEN, Share::WHOLE);
        assert!(with(wrong, good).0 == without.0, "{right} {down} {blur}");
        assert!(with(None, wrong).0 == alone.0, "{right} {down} {blur}");
    }
}

/// Neither the layer nor its first shadow is on the canvas, and the first one goes further than the second.
#[test]
fn a_second_shadow_comes_from_beside_the_canvas() {
    let card = card();
    let card = card.as_ref().unwrap();
    for turn in [0.0, 180.0] {
        let look = Look {
            shadow: fall(0.0, 30.0, 0.0, GREEN, Share::WHOLE),
            second_shadow: fall(0.0, 20.0, 0.0, BLUE, Share::WHOLE),
            ..Default::default()
        };
        let at = Place {
            turn,
            ..place(8.0, -44.0, 16.0, 8.0)
        };
        let one = Layer {
            look,
            ..layer(colour(RED), at)
        };
        card.draw(Ground::Black, &[one])
            .is_only([8, 6, 24, 14], BLUE);
    }
}

/// Only what is under it is its own: the light and the blur of a layer have nothing of its shadows.
#[test]
fn a_shadow_neither_shines_nor_is_blurred_with_its_layer() {
    let card = card();
    let card = card.as_ref().unwrap();
    let with = |shadow| {
        let look = Look {
            blur: 3.0,
            bloom: Some(Bloom {
                from: 0.1,
                knee: 0.0,
                blur: 4.0,
                share: 1.0,
            }),
            shadow,
            second_shadow: shadow,
            ..Default::default()
        };
        let one = Layer {
            look,
            ..layer(
                card.picture([4, 4], Form::Opaque, |_, _| [90, 0, 0, 255]),
                place(8.0, 8.0, 16.0, 16.0),
            )
        };
        card.draw(Ground::Black, &[one])
    };
    let (without, under) = (with(None), with(fall(3.0, 0.0, 2.0, WHITE, Share::WHOLE)));
    for (x, y) in [(8, 8), (16, 16), (23, 23), (23, 12)] {
        under.is(x, y, without.at(x, y));
    }
    assert!(under.at(25, 16)[1] > 200);
}
