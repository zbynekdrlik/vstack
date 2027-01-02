//! One scene that is seen through several windows, each in its own part of the target.

use super::*;

const LEFT: [f32; 4] = [0.0, 0.0, 32.0, 32.0];
const RIGHT: [f32; 4] = [32.0, 0.0, 32.0, 32.0];

/// Red, green, blue and white, each 32 points wide and high, on a canvas of 64 x 64.
fn scene(card: &Card) -> Layer {
    let picture = card.picture([32, 32], Form::Opaque, fields);
    layer(picture, place(0.0, 0.0, 64.0, 64.0))
}

#[test]
fn a_window_shows_its_part_in_its_place_and_nothing_outside() {
    let card = card();
    let card = card.as_ref().unwrap();
    let scene = [scene(card)];
    for (from, colour) in [
        ([4.0, 4.0, 16.0, 8.0], RED),
        ([40.0, 4.0, 16.0, 8.0], GREEN),
        ([4.0, 40.0, 16.0, 8.0], BLUE),
        ([40.0, 40.0, 16.0, 8.0], WHITE),
    ] {
        for to in [[8.0, 4.0, 16.0, 8.0], [8.0, 4.0, 40.0, 20.0]] {
            let [left, top, width, height] = to.map(|side| side as u32);
            card.windows(Ground::Black, &[(Window { from, to }, &scene)])
                .is_only([left, top, left + width, top + height], colour);
        }
    }
}

#[test]
fn every_window_has_its_own_layers_and_the_last_one_lies_on_top() {
    let card = card();
    let card = card.as_ref().unwrap();
    let scene = [scene(card)];
    let other = [layer(colour(WHITE), place(32.0, 0.0, 16.0, 32.0))];
    let windows: [(Window, &[Layer]); 4] = [
        // The sides of the scene are changed.
        (
            Window {
                from: RIGHT,
                to: LEFT,
            },
            &scene,
        ),
        (
            Window {
                from: LEFT,
                to: RIGHT,
            },
            &scene,
        ),
        (
            Window {
                from: RIGHT,
                to: RIGHT,
            },
            &other,
        ),
        (
            Window {
                from: LEFT,
                to: LEFT,
            },
            &[],
        ),
    ];
    let seen = card.windows(Ground::Black, &windows);
    seen.is(5, 5, GREEN);
    seen.is(60, 5, RED);
    seen.is(33, 5, WHITE);
}

#[test]
fn what_no_window_shows_is_the_ground() {
    let card = card();
    let card = card.as_ref().unwrap();
    let window = Window {
        from: LEFT,
        to: LEFT,
    };
    for (ground, rest) in [(Ground::Black, BLACK), (Ground::Nothing, [0; 4])] {
        let seen = card.windows(ground, &[(window, &[scene(card)])]);
        seen.is(5, 5, RED);
        seen.is(40, 5, rest);
    }
    card.windows(Ground::Black, &[]).is_only([0; 4], RED);
}

/// The part that is left is neither moved nor made larger.
#[test]
fn what_hangs_over_the_target_is_cut_off() {
    let card = card();
    let card = card.as_ref().unwrap();
    let scene = [scene(card)];
    let window = |to| Window {
        from: [0.0, 0.0, 64.0, 64.0],
        to,
    };
    // Half as large: the colours change 16 points from its corner.
    let seen = card.windows(Ground::Black, &[(window([-8.0, -8.0, 32.0, 32.0]), &scene)]);
    for (x, y, colour) in [
        (7, 7, RED),
        (8, 7, GREEN),
        (7, 8, BLUE),
        (8, 8, WHITE),
        (23, 23, WHITE),
        (24, 23, BLACK),
        (23, 24, BLACK),
    ] {
        seen.is(x, y, colour);
    }
    let seen = card.windows(Ground::Black, &[(window([40.0, 8.0, 32.0, 32.0]), &scene)]);
    for (x, y, colour) in [
        (39, 8, BLACK),
        (40, 7, BLACK),
        (55, 23, RED),
        (56, 23, GREEN),
        (55, 24, BLUE),
        (56, 24, WHITE),
    ] {
        seen.is(x, y, colour);
    }
}

#[test]
fn a_window_that_shows_nothing_is_left_out() {
    let card = card();
    let card = card.as_ref().unwrap();
    let scene = [scene(card)];
    let all = [0.0, 0.0, 64.0, 32.0];
    for (from, to) in [
        (all, [64.0, 0.0, 64.0, 32.0]),
        (all, [0.0, -32.0, 64.0, 32.0]),
        (all, [0.0, 0.0, 0.0, 32.0]),
        (all, [0.0, 0.0, f32::INFINITY, 32.0]),
        (all, [f32::NAN, 0.0, 64.0, 32.0]),
        ([0.0, 0.0, 0.0, 32.0], all),
        ([0.0, 0.0, 64.0, -32.0], all),
        ([0.0, f32::NAN, 64.0, 32.0], all),
    ] {
        card.windows(Ground::Black, &[(Window { from, to }, &scene)])
            .is_only([0; 4], RED);
    }
}

/// An edge is one point of the target wide, also where the scales across and down are not the same.
#[test]
fn an_edge_is_as_fine_as_the_target() {
    let card = card();
    let card = card.as_ref().unwrap();
    // Three points for one across, two down: the square goes from 12.75 to 36.75 and from 8.5 to 24.5.
    let window = Window {
        from: [0.0, 0.0, 16.0, 16.0],
        to: [0.0, 0.0, 48.0, 32.0],
    };
    // A square that is turned by a quarter is the same one, but its sides have changed.
    for turn in [0.0, 90.0, 180.0] {
        let square = Place {
            turn,
            ..place(4.25, 4.25, 8.0, 8.0)
        };
        let seen = card.windows(Ground::Black, &[(window, &[layer(colour(WHITE), square)])]);
        for (x, y, grey) in [
            (11, 16, 0),
            (12, 16, 64),
            (13, 16, 255),
            (35, 16, 255),
            (36, 16, 191),
            (37, 16, 0),
            (20, 7, 0),
            (20, 8, 128),
            (20, 9, 255),
            (20, 24, 128),
            (20, 25, 0),
        ] {
            let wanted = [grey, grey, grey, 255];
            seen.is(x, y, wanted);
        }
    }
}

/// A scene with everything that has a length in it, each of them `times` as long, and from this corner.
fn lengths(card: &Card, [left, top]: [f32; 2], times: f32) -> Vec<(&'static str, Layer)> {
    let picture = card.picture([32, 32], Form::Opaque, fields);
    let one = |turn, look: Look| {
        let Place {
            left: x,
            top: y,
            width,
            height,
            ..
        } = place(6.0, 5.0, 14.0, 9.0);
        let place = Place {
            left: (x - left) * times,
            top: (y - top) * times,
            width: width * times,
            height: height * times,
            turn,
        };
        Layer {
            look,
            ..layer(picture.clone(), place)
        }
    };
    let blur = Look {
        blur: 2.0 * times,
        ..Default::default()
    };
    let fall = Shadow {
        right: 3.0 * times,
        down: -2.0 * times,
        blur: 2.0 * times,
        colour: [1.0, 0.5, 0.0],
        share: Share::of(3, 4),
    };
    let fall = Look {
        shadow: Some(fall),
        ..Default::default()
    };
    let falls = Look {
        second_shadow: fall.shadow.map(|one| Shadow {
            right: -4.0 * times,
            colour: [0.0, 0.5, 1.0],
            ..one
        }),
        ..fall
    };
    let edges = Look {
        soft: [3.0, 1.0, 0.0, 4.0].map(|side| side * times),
        vignette: Some(Vignette {
            rim: Rim::Oval { from: 0.2, to: 1.0 },
            at: Cut::default(),
            share: 0.8,
            clears: false,
        }),
        ..Default::default()
    };
    let waves = Look {
        wave: Some(Wave {
            curve: Curve::Sine,
            angle: 20.0,
            high: 0.4,
            steep: 9.0,
            along: 2.0,
            at: Cut::default(),
            goes_on: true,
        }),
        apart: Some(Apart {
            right: [0.1, 0.0, -0.2],
            at: Cut::default(),
        }),
        ..Default::default()
    };
    let round = Look {
        sweep: Some(Sweep {
            angle: 37.0,
            power: 3.0,
            least: 0.1,
            middle: [0.5, 0.4],
        }),
        ..Default::default()
    };
    let corners = Look {
        vignette: Some(Vignette {
            rim: Rim::Corners {
                power: 0.6,
                less: 0.1,
                steep: 1.76,
            },
            at: Cut {
                left: -0.5,
                ..Cut::default()
            },
            share: 0.8,
            clears: true,
        }),
        ..Default::default()
    };
    let light = Look {
        bloom: Some(Bloom {
            from: 0.3,
            knee: 0.1,
            blur: 3.0 * times,
            share: 0.8,
        }),
        ..Default::default()
    };
    let both = Look {
        blur: 2.0 * times,
        ..light
    };
    vec![
        ("shining", one(0.0, light)),
        ("shining and turned", one(30.0, light)),
        ("shining and blurred", one(0.0, both)),
        ("plain", one(0.0, Look::default())),
        ("turned", one(30.0, Look::default())),
        ("blurred", one(0.0, blur)),
        ("blurred and turned", one(30.0, blur)),
        ("with a shadow", one(0.0, fall)),
        ("with a shadow and turned", one(30.0, fall)),
        (
            "spilling",
            one(
                0.0,
                Look {
                    spills: true,
                    ..both
                },
            ),
        ),
        (
            "spilling and turned",
            one(
                30.0,
                Look {
                    spills: true,
                    ..both
                },
            ),
        ),
        (
            "only its light spilling",
            one(
                30.0,
                Look {
                    spills: true,
                    ..light
                },
            ),
        ),
        ("with two shadows", one(0.0, falls)),
        ("with two shadows and turned", one(30.0, falls)),
        ("soft", one(0.0, edges)),
        ("soft and turned", one(30.0, edges)),
        ("with corners", one(30.0, corners)),
        ("with a light that goes round", one(30.0, round)),
        ("in a wave", one(0.0, waves)),
        (
            "in a wave, blurred and turned",
            one(
                30.0,
                Look {
                    blur: 2.0 * times,
                    ..waves
                },
            ),
        ),
    ]
}

/// How far two pictures are apart where they are the furthest, and where that is.
pub fn apart(one: &Seen, other: &Seen) -> (u8, usize) {
    let far = |(number, (a, b)): (usize, (&[u8; 4], &[u8; 4]))| {
        let far = a.iter().zip(b).map(|(a, b)| a.abs_diff(*b)).max();
        (far.unwrap(), number)
    };
    let all = one.0.iter().zip(&other.0).enumerate().map(far);
    all.max().unwrap()
}

/// Blurs, shadows and edges are as fine as the points of the target, not as those of the canvas.
#[test]
fn a_window_of_four_times_the_size_is_as_a_scene_four_times_as_large() {
    let card = card();
    let card = card.as_ref().unwrap();
    let window = Window {
        from: [8.0, 4.0, 16.0, 8.0],
        to: [0.0, 0.0, 64.0, 32.0],
    };
    let small = lengths(card, [0.0, 0.0], 1.0);
    let large = lengths(card, [8.0, 4.0], 4.0);
    for ((what, small), (_, large)) in small.into_iter().zip(large) {
        let window = card.windows(Ground::Black, &[(window, &[small])]);
        let whole = card.draw(Ground::Black, &[large]);
        let (far, at) = apart(&window, &whole);
        assert!(far <= 1, "{what}: {far} apart at {at}");
        assert!(whole.0.iter().any(|point| *point != BLACK), "{what}");
    }
}

/// A point across is a quarter of one of the canvas, and one down is a half.
#[test]
fn a_blur_goes_as_far_down_as_across_when_the_scales_are_not_the_same() {
    let card = card();
    let card = card.as_ref().unwrap();
    let window = Window {
        from: [0.0, 0.0, 16.0, 16.0],
        to: [0.0, 0.0, 64.0, 32.0],
    };
    let square = |x, y| match (8..24).contains(&x) && (8..24).contains(&y) {
        true => WHITE,
        false => BLACK,
    };
    let picture = card.picture([32, 32], Form::Opaque, square);
    // So fine that its own edge is as sharp as the target.
    let finer = card.picture([128, 128], Form::Opaque, |x, y| square(x / 4, y / 4));
    let blur = Look {
        blur: 3.0,
        ..Default::default()
    };
    let fall = Look {
        shadow: shadow(3.0, [1.0; 3]),
        ..Default::default()
    };
    let light = Look {
        bloom: Some(Bloom {
            from: 0.5,
            knee: 0.0,
            blur: 3.0,
            share: 2.0,
        }),
        ..Default::default()
    };
    // All are a white square from 4 to 12 whose edge is spread, once over it and twice only outside.
    for (what, one) in [
        (
            "a picture",
            Layer {
                look: blur,
                ..layer(picture, place(0.0, 0.0, 16.0, 16.0))
            },
        ),
        (
            "a light",
            Layer {
                look: light,
                ..layer(finer, place(0.0, 0.0, 16.0, 16.0))
            },
        ),
        (
            "a shadow",
            Layer {
                look: fall,
                ..layer(colour(BLACK), place(4.0, 4.0, 8.0, 8.0))
            },
        ),
    ] {
        let seen = card.windows(Ground::Black, &[(window, &[one])]);
        // One point down lies as far from the edge as the middle between two across.
        for far in 0..6 {
            let down = i32::from(seen.at(32, 24 + far)[0]);
            let across = [0, 1].map(|next| i32::from(seen.at(48 + 2 * far + next, 16)[0]));
            let across = (across[0] + across[1]) / 2;
            let said = format!("{what}, {far}: {down} down and {across} across");
            assert!((down - across).abs() <= 3, "{said}");
            assert!(far > 0 || (80..125).contains(&down), "{said}");
            assert!(far < 5 || down <= 2, "{said}");
        }
    }
}

/// The light is as fine as the finer side, so several of its points lie on one of the target on the other.
#[test]
fn a_thin_light_is_seen_when_the_scales_are_not_the_same() {
    let card = card();
    let card = card.as_ref().unwrap();
    let window = Window {
        from: [0.0, 0.0, 16.0, 16.0],
        to: [0.0, 0.0, 64.0, 16.0],
    };
    let look = Look {
        bloom: Some(Bloom {
            from: 0.5,
            knee: 0.0,
            blur: 0.0,
            share: 0.8,
        }),
        ..Default::default()
    };
    for line in 32..36 {
        let picture = card.picture([64, 64], Form::Opaque, |_, y| match y == line {
            true => WHITE,
            false => BLACK,
        });
        let one = Layer {
            look,
            ..layer(picture, place(0.0, 0.0, 16.0, 16.0))
        };
        let seen = card.windows(Ground::Black, &[(window, &[one])]);
        // A quarter of the point, and 0.8 times a half of a quarter of light.
        seen.is(30, 8, [89, 89, 89, 255]);
    }
}

#[test]
fn a_window_of_the_same_size_is_that_part_of_the_whole() {
    let card = card();
    let card = card.as_ref().unwrap();
    // A part of each layer lies in it, and a part of each shadow.
    let window = Window {
        from: [10.0, 2.0, 32.0, 10.0],
        to: [24.0, 16.0, 32.0, 10.0],
    };
    for (what, one) in lengths(card, [0.0, 0.0], 1.0) {
        let one = [one];
        let (whole, part) = (
            card.draw(Ground::Black, &one),
            card.windows(Ground::Black, &[(window, &one)]),
        );
        for y in 0..10 {
            for x in 0..32 {
                let (wanted, seen) = (whole.at(10 + x, 2 + y), part.at(24 + x, 16 + y));
                let near = seen.iter().zip(wanted).all(|(a, b)| a.abs_diff(b) <= 1);
                assert!(near, "{what}, ({x}, {y}): {seen:?} and not {wanted:?}");
            }
        }
    }
}
