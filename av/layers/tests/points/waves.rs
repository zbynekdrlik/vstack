//! A wave in the picture of a layer, and its three colours beside each other.

use super::*;
use std::f64::consts::TAU;

/// On a canvas of 64 x 32 the red of a point says how far to the right it lies, and its green how far down.
fn places(card: &Card) -> Picture {
    card.picture(CANVAS, Form::Opaque, |x, y| {
        [4 * x as u8 + 2, 8 * y as u8 + 4, 0, 255]
    })
}

/// From where in the picture a point comes, to the right and down.
fn from([red, green, ..]: [u8; 4]) -> [f64; 2] {
    [(red, 4.0), (green, 8.0)].map(|(light, step)| f64::from(light) / step)
}

fn wave(curve: Curve, angle: f32, high: f32, steep: f32, along: f64) -> Wave {
    Wave {
        curve,
        angle,
        high,
        steep,
        along,
        at: Cut::default(),
        goes_on: true,
    }
}

fn waves(wave: Wave) -> Look {
    Look {
        wave: Some(wave),
        ..Default::default()
    }
}

/// As it was measured in Arena: `u` to the right and `v` up, from 0 to 1, and its angle against the clock.
fn measured(wave: &Wave, [x, y]: [f64; 2], form: impl Fn(f64) -> f64) -> ([f64; 2], f64) {
    let (high, steep) = (f64::from(wave.high), f64::from(wave.steep));
    let (sin, cos) = f64::from(-wave.angle).to_radians().sin_cos();
    let (u, v) = (x - cos * high / 4.0, 1.0 - y - sin * high / 4.0);
    let phase = steep * (u * sin + v * cos) + wave.along;
    let far = high / 2.0 * form(phase);
    ([u + cos * far, 1.0 - (v + sin * far)], phase)
}

/// How much is left of the way to the next whole number, or to the last one.
fn to_a_jump(phase: f64) -> f64 {
    (2.0 * phase - (2.0 * phase).round()).abs()
}

#[test]
fn a_wave_moves_every_point_as_in_arena() {
    let card = card();
    let card = card.as_ref().unwrap();
    let picture = places(card);
    for (curve, form) in [
        (Curve::Sine, (|phase| phase.sin()) as fn(f64) -> f64),
        (Curve::Steps, |phase| {
            f64::from(u8::from(phase.rem_euclid(1.0) > 0.5))
        }),
        (Curve::Saw, |phase| phase.rem_euclid(1.0)),
        (Curve::Triangle, |phase| {
            (2.0 * phase.rem_euclid(1.0) - 1.0).abs()
        }),
    ] {
        for angle in [0.0, 30.0, 90.0, 200.0, -45.0, 766.0] {
            for (steep, along) in [(7.0, 0.3), (-3.0, 5.0), (2.0, -1e9), (11.0, 1e9 + 0.25)] {
                let wave = wave(curve, angle, 0.3, steep, along);
                let one = Layer {
                    look: waves(wave),
                    ..layer(picture.clone(), ALL)
                };
                let seen = card.draw(Ground::Nothing, &[one]);
                for (x, y) in (0..64)
                    .step_by(3)
                    .flat_map(|x| (0..32).map(move |y| (x, y)))
                {
                    let at = [f64::from(x) + 0.5, f64::from(y) + 0.5];
                    let (wanted, phase) = measured(&wave, [at[0] / 64.0, at[1] / 32.0], form);
                    if curve != Curve::Sine && to_a_jump(phase) < 0.01 {
                        continue;
                    }
                    let wanted = [
                        (wanted[0] * 64.0).clamp(0.5, 63.5),
                        (wanted[1] * 32.0).clamp(0.5, 31.5),
                    ];
                    let seen = from(seen.at(x, y));
                    let far = [0, 1].map(|side| (seen[side] - wanted[side]).abs());
                    // As fine as the red and the green can say it.
                    assert!(
                        far[0] < 0.2 && far[1] < 0.1,
                        "{wave:?} {x} {y}: {seen:?} and not {wanted:?}"
                    );
                }
            }
        }
    }
}

/// Of a noise only so much is the same: where it is the same step, and between which two places it goes.
#[test]
fn a_noise_moves_whole_steps_by_chance() {
    let card = card();
    let card = card.as_ref().unwrap();
    let picture = places(card);
    // Down 16 steps, two points each, and to the right.
    let draw = |along: f64| {
        let one = Layer {
            look: waves(wave(Curve::Noise, 0.0, 1.0, 16.0, along)),
            ..layer(picture.clone(), ALL)
        };
        let seen = card.draw(Ground::Nothing, &[one]);
        let steps: Vec<u8> = (0..16)
            .map(|step| {
                let of = [2 * step, 2 * step + 1].map(|y| seen.at(32, y)[0]);
                assert_eq!(of[0], of[1], "{step}");
                of[0]
            })
            .collect();
        steps
    };
    let steps = draw(0.0);
    for one in &steps {
        // From -0.05 to 0.05 of the width.
        let far = f64::from(*one) / 4.0 - 32.5;
        assert!(far.abs() <= 3.3, "{far}");
    }
    let (most, least) = (steps.iter().max().unwrap(), steps.iter().min().unwrap());
    assert!(most - least > 12, "{steps:?}");
    // Three steps later each of them is three further down.
    assert_eq!(draw(3.0)[3..], steps[..13]);
    assert_ne!(draw(1.0), steps);
    // Of many of them one is nearly 0.4 and another nearly 0.6, and none is less or more. So high a wave goes up to
    // 0.4 of the width to each side.
    let high = |along: f64| {
        let one = Layer {
            look: waves(wave(Curve::Noise, 0.0, 8.0, 16.0, along)),
            ..layer(picture.clone(), ALL)
        };
        let seen = card.draw(Ground::Nothing, &[one]);
        (0..16).map(move |step| f64::from(seen.at(32, 2 * step)[0]) / 4.0 - 32.5)
    };
    let far: Vec<f64> = (0..16)
        .flat_map(|turn| high(f64::from(16 * turn)))
        .collect();
    let (least, most) = (
        far.iter().fold(0.0, |a, b| b.min(a)),
        far.iter().fold(0.0, |a, b| b.max(a)),
    );
    assert!(
        (-25.9..-24.6).contains(&least) && (24.6..25.9).contains(&most),
        "{least} {most}"
    );
    // It begins again, and nothing jumps there.
    assert_eq!(draw(4096.0), steps);
    assert_eq!(draw(-4096.0 * 1e6), steps);
    let (before, after) = (draw(4095.0), draw(4097.0));
    assert_eq!(after[2..], before[..14]);
}

/// The same as a larger layer of which only a part is there, also when it is turned or mirrored.
#[test]
fn a_part_of_a_picture_has_the_wave_of_all_of_it() {
    let card = card();
    let card = card.as_ref().unwrap();
    let picture = places(card);
    let whole = place(8.0, 4.0, 48.0, 24.0);
    let part = place(36.0, 8.0, 20.0, 16.0);
    let cut = Cut {
        left: 28.0 / 48.0,
        top: 4.0 / 24.0,
        right: 1.0,
        bottom: 20.0 / 24.0,
    };
    let at = Cut {
        left: -28.0 / 20.0,
        top: -4.0 / 16.0,
        right: 1.0,
        bottom: 20.0 / 16.0,
    };
    for goes_on in [true, false] {
        for (curve, high) in [(Curve::Sine, 0.4), (Curve::Noise, 2.0)] {
            let wave = Wave {
                goes_on,
                ..wave(curve, 25.0, high, 9.0, 1.0)
            };
            let apart = Apart {
                right: [0.1, -0.2, 0.0],
                at: Cut::default(),
            };
            for (wave, apart) in [
                (Some(wave), None),
                (None, Some(apart)),
                (Some(wave), Some(apart)),
            ] {
                let draw = |place: Place, cut: Cut, at: Cut| {
                    let look = Look {
                        wave: wave.map(|one| Wave { at, ..one }),
                        apart: apart.map(|one| Apart { at, ..one }),
                        ..Default::default()
                    };
                    let one = Layer {
                        cut,
                        look,
                        ..layer(picture.clone(), place)
                    };
                    card.draw(Ground::Nothing, &[one])
                };
                let wanted = draw(whole, Cut::default(), Cut::default());
                let seen = draw(part, cut, at);
                let upside_down = Place {
                    turn: 180.0,
                    ..part
                };
                let upside_down = draw(upside_down, cut, at);
                let across = |one: Cut| Cut {
                    left: one.right,
                    right: one.left,
                    ..one
                };
                // The point that was at the left side lies at the right one, and so does the picture.
                let mirrored = Cut {
                    left: 1.0 - at.left,
                    right: 1.0 - at.right,
                    ..at
                };
                let mirrored = draw(part, across(cut), mirrored);
                for y in 8..24 {
                    for x in 36..56 {
                        let wanted = wanted.at(x, y);
                        seen.is(x, y, wanted);
                        upside_down.is(91 - x, 31 - y, wanted);
                        mirrored.is(91 - x, y, wanted);
                    }
                }
            }
        }
    }
}

/// Where a wave takes points from beside the picture, its edge goes on, or nothing is.
#[test]
fn beside_the_picture_of_a_wave_its_edge_goes_on_or_nothing_is() {
    let card = card();
    let card = card.as_ref().unwrap();
    // A half of it is moved by a quarter of the layer to the right, and the other half as far to the left.
    let wave = wave(Curve::Steps, 0.0, 1.0, 1.0, 0.0);
    for goes_on in [true, false] {
        // That is its left edge, and its right one.
        let beside = |edge| if goes_on { edge } else { [0; 4] };
        let one = Layer {
            look: waves(Wave { goes_on, ..wave }),
            ..layer(places(card), ALL)
        };
        let seen = card.draw(Ground::Nothing, &[one]);
        // Down there the phase is below a half, so the picture is taken from further left.
        seen.is(5, 24, beside([2, 196, 0, 255]));
        seen.is(15, 24, beside([2, 196, 0, 255]));
        seen.is(17, 24, [6, 196, 0, 255]);
        seen.is(46, 8, [250, 68, 0, 255]);
        seen.is(50, 8, beside([254, 68, 0, 255]));
    }
}

/// Each of them is moved to the right, and what leaves the picture there comes in from the left.
#[test]
fn three_colours_lie_beside_each_other() {
    let card = card();
    let card = card.as_ref().unwrap();
    let stripe = |clear: [u8; 4]| {
        card.picture(CANVAS, Form::Straight, move |x, _| {
            if (30..34).contains(&x) { WHITE } else { clear }
        })
    };
    let apart = |right: [f32; 3]| Look {
        apart: Some(Apart {
            right,
            at: Cut::default(),
        }),
        ..Default::default()
    };
    let draw = |picture: &Picture, look| {
        let one = Layer {
            look,
            ..layer(picture.clone(), ALL)
        };
        card.draw(Ground::Nothing, &[one])
    };
    let look = apart([0.25, 0.0, -0.5]);
    // What is beside the stripe is clear, and each colour of it covers.
    let seen = draw(&stripe([0; 4]), look);
    for x in 0..64 {
        let wanted = match x {
            46..50 => RED,
            30..34 => GREEN,
            0..2 | 62..64 => BLUE,
            _ => [0; 4],
        };
        seen.is(x, 9, wanted);
    }
    // Nearer together they are white where all three are, and the rest of them has the colours at its sides.
    let seen = draw(&stripe(BLACK), apart([1.0 / 64.0, 0.0, -1.0 / 64.0]));
    for (x, wanted) in [
        (28, BLACK),
        (29, BLUE),
        (30, [0, 255, 255, 255]),
        (31, WHITE),
        (32, WHITE),
        (33, [255, 255, 0, 255]),
        (34, RED),
        (35, BLACK),
    ] {
        seen.is(x, 9, wanted);
    }
    // A whole round is none, and none is none.
    let places = places(card);
    let plain = draw(&places, Look::default());
    for right in [[0.0; 3], [1.0, -1.0, 2.0]] {
        let seen = draw(&places, apart(right));
        for (x, y) in (0..64).flat_map(|x| (0..32).map(move |y| (x, y))) {
            seen.is(x, y, plain.at(x, y));
        }
    }
}

/// The wave comes after the bloom, and then the colours beside each other. What lies on the layer stays there.
#[test]
fn a_wave_has_its_place_among_the_others() {
    let card = card();
    let card = card.as_ref().unwrap();
    // It moves all of the picture by a quarter of the layer to the right.
    let moves = Wave {
        goes_on: false,
        ..wave(Curve::Saw, 0.0, 1.0, 0.0, 0.0)
    };
    let stripe = card.picture(CANVAS, Form::Straight, |x, _| {
        if (20..24).contains(&x) { WHITE } else { [0; 4] }
    });
    let draw = |look| {
        let one = Layer {
            look,
            ..layer(stripe.clone(), ALL)
        };
        card.draw(Ground::Nothing, &[one])
    };
    let bloom = Look {
        bloom: Some(Bloom {
            from: 0.0,
            knee: 0.0,
            blur: 4.0,
            share: 0.5,
        }),
        ..Default::default()
    };
    let blur = Look {
        blur: 4.0,
        ..Default::default()
    };
    let tint = Look {
        tint: Some([0.0, 1.0, 0.5]),
        ..blur
    };
    for look in [bloom, blur, tint] {
        let (plain, moved) = (
            draw(look),
            draw(Look {
                wave: Some(moves),
                ..look
            }),
        );
        assert!((5..250).contains(&plain.at(24, 9)[3]));
        for x in 16..64 {
            moved.is(x, 9, plain.at(x - 16, 9));
        }
        // One after the other: a green one where the wave has it, and the others beside it.
        let apart = Apart {
            right: [0.25, 0.0, 0.25],
            at: Cut::default(),
        };
        let both = draw(Look {
            wave: Some(moves),
            apart: Some(apart),
            ..look
        });
        for x in 32..64 {
            let [green, others] = [0, 16].map(|far| moved.at(x - far, 9));
            let covers = green[3].max(others[3]);
            both.is(x, 9, [others[0], green[1], others[2], covers]);
        }
    }
    // A vignette and a light that goes round lie on the layer, and its shadow is that of the picture.
    let half = Look {
        vignette: Some(Vignette {
            rim: Rim::Oval {
                from: 0.5,
                to: 0.501,
            },
            at: Cut::default(),
            share: 1.0,
            clears: true,
        }),
        ..Default::default()
    };
    let seen = draw(Look {
        wave: Some(moves),
        ..half
    });
    seen.is(37, 16, WHITE);
    seen.is(37, 4, [0; 4]);
    let falls = draw(Look {
        wave: Some(moves),
        shadow: shadow(0.0, [1.0, 0.0, 0.0]).map(|one| Shadow {
            right: 0.0,
            down: 0.0,
            ..one
        }),
        ..Default::default()
    });
    falls.is(22, 9, RED);
    falls.is(38, 9, WHITE);
}

/// A wave moves a layer with every blend, and it is mixed as the same one without a wave that lies there.
#[test]
fn a_layer_in_a_wave_is_mixed_as_any_other() {
    let card = card();
    let card = card.as_ref().unwrap();
    let stripe = |from: u32| {
        card.picture(CANVAS, Form::Straight, move |x, _| match x {
            x if (from..from + 8).contains(&x) => [204, 102, 51, 153],
            _ => [0; 4],
        })
    };
    // By a quarter of the layer to the right.
    let wave = waves(wave(Curve::Saw, 0.0, 1.0, 0.0, 0.0));
    let under = || layer(colour([102, 153, 204, 255]), place(0.0, 0.0, 64.0, 16.0));
    let mut seen = Vec::new();
    for blend in [
        Blend::Over,
        Blend::Add,
        Blend::Screen,
        Blend::Sum,
        Blend::Multiply,
    ] {
        let draw = |from, look| {
            let one = Layer {
                look,
                blend,
                share: Share::of(3, 4),
                ..layer(stripe(from), ALL)
            };
            card.draw(Ground::Nothing, &[under(), one])
        };
        let (moved, there) = (draw(8, wave), draw(24, Look::default()));
        for (x, y) in (0..64).flat_map(|x| [4, 24].map(|y| (x, y))) {
            moved.is(x, y, there.at(x, y));
        }
        seen.push(moved.at(28, 4));
    }
    // Each in its own way.
    for (at, one) in seen.iter().enumerate() {
        assert!(!seen[..at].contains(one), "{seen:?}");
    }
}

/// What is beside the canvas comes in by a wave and by the colours beside each other, also when the layer is blurred
/// and only what is needed of it is made.
#[test]
fn a_wave_brings_in_what_lies_beside_the_canvas() {
    let card = card();
    let card = card.as_ref().unwrap();
    // 2048 points wide, and the canvas shows those from 992 on. White lies 1/8 of it further left, and at its end.
    let wall = card.picture([2048, 2], Form::Opaque, |x, _| {
        if (700..840).contains(&x) || x >= 1900 {
            WHITE
        } else {
            BLACK
        }
    });
    let blur = Look {
        blur: 3.0,
        ..Default::default()
    };
    // By an eighth of the picture to the right.
    let wave = Wave {
        goes_on: true,
        ..wave(Curve::Saw, 0.0, 0.5, 0.0, 0.0)
    };
    let apart = Apart {
        right: [0.125, 0.0, 0.5],
        at: Cut::default(),
    };
    let draw = |look| {
        let one = Layer {
            look,
            ..layer(wall.clone(), place(-992.0, 0.0, 2048.0, 32.0))
        };
        card.draw(Ground::Black, &[one])
    };
    let waves = draw(Look {
        wave: Some(wave),
        ..blur
    });
    waves.is(32, 16, WHITE);
    let beside = draw(Look {
        apart: Some(apart),
        ..blur
    });
    beside.is(32, 16, RED);
    let apart = Apart {
        right: [-0.45, 0.55, 0.0],
        ..apart
    };
    let round = draw(Look {
        apart: Some(apart),
        ..blur
    });
    // From 1945 of the picture, and from beyond its left side, which is its right one.
    round.is(32, 16, [255, 255, 0, 255]);
}

/// Of a cut picture only what is cut out belongs to the layer, and not the points beside that.
#[test]
fn nothing_beside_a_cut_picture_is_seen_in_a_wave() {
    let card = card();
    let card = card.as_ref().unwrap();
    // Red and green, and white all around them.
    let picture = card.picture([8, 4], Form::Opaque, |x, _| match x {
        2..4 => RED,
        4..6 => GREEN,
        _ => WHITE,
    });
    let cut = Cut {
        left: 0.25,
        right: 0.75,
        ..Cut::default()
    };
    let draw = |cut: Cut, look| {
        let one = Layer {
            cut,
            look,
            ..layer(picture.clone(), ALL)
        };
        card.draw(Ground::Nothing, &[one])
    };
    // By a quarter of the picture to the right.
    let wave = wave(Curve::Saw, 0.0, 1.0, 0.0, 0.0);
    let apart = Apart {
        right: [0.25; 3],
        at: Cut::default(),
    };
    let mirrored = Cut {
        left: cut.right,
        right: cut.left,
        ..cut
    };
    for (cut, left, right) in [(cut, RED, GREEN), (mirrored, GREEN, RED)] {
        let waved = draw(cut, waves(wave));
        let beside = draw(
            cut,
            Look {
                apart: Some(apart),
                ..Default::default()
            },
        );
        for x in 0..64 {
            assert_eq!(waved.at(x, 9)[2], 0, "{x}");
            assert_eq!(beside.at(x, 9)[2], 0, "{x}");
        }
        for (x, of_wave, of_apart) in [(2, left, right), (20, left, left), (60, right, right)] {
            waved.is(x, 9, of_wave);
            beside.is(x, 9, of_apart);
        }
    }
}

/// A texture has more points than its picture, and a clip can be larger than both.
#[test]
fn what_is_stored_beside_a_picture_is_not_seen_in_a_wave() {
    let card = card();
    let card = card.as_ref().unwrap();
    let point = |x, y| if x < 24 && y < 20 { RED } else { GREEN };
    let picture = card.stored([32, 32], [24, 20], Form::Opaque, point);
    let at = Cut {
        left: -0.2,
        top: -0.2,
        right: 1.2,
        bottom: 1.2,
    };
    let wave = Wave {
        at,
        ..wave(Curve::Sine, 40.0, 1.0, 9.0, 0.0)
    };
    let apart = Apart {
        right: [0.4, 0.3, 0.1],
        at,
    };
    for look in [
        waves(wave),
        Look {
            apart: Some(apart),
            ..Default::default()
        },
    ] {
        let one = Layer {
            look,
            ..layer(picture.clone(), ALL)
        };
        let seen = card.draw(Ground::Black, &[one]);
        assert!(seen.0.iter().all(|[_, green, ..]| *green <= 1), "{look:?}");
    }
}

/// The middle of a point that an edge of the layer cuts can lie beside the picture.
#[test]
fn an_edge_of_the_layer_has_the_colours_of_its_own_side() {
    let card = card();
    let card = card.as_ref().unwrap();
    let picture = card.picture([2, 1], Form::Opaque, |x, _| [RED, BLUE][x as usize]);
    let one = |right: f32| {
        let look = Look {
            apart: Some(Apart {
                right: [right; 3],
                at: Cut::default(),
            }),
            ..Default::default()
        };
        let one = Layer {
            look,
            ..layer(picture.clone(), place(8.75, 0.0, 31.5, 32.0))
        };
        card.draw(Ground::Nothing, &[one])
    };
    // A quarter of each lies on it.
    for right in [0.0, 1.0] {
        one(right).is(8, 9, [64, 0, 0, 64]);
        one(right).is(40, 9, [0, 0, 64, 64]);
    }
}

/// Of a layer that spills nothing is beside its picture, so nothing comes in from there.
#[test]
fn nothing_goes_round_in_a_layer_that_spills() {
    let card = card();
    let card = card.as_ref().unwrap();
    let apart = Some(Apart {
        right: [0.25, 0.0, -0.25],
        at: Cut::default(),
    });
    let look = Look {
        blur: 2.0,
        spills: true,
        apart,
        ..Default::default()
    };
    let one = Layer {
        look,
        ..layer(colour(WHITE), place(20.0, 4.0, 24.0, 24.0))
    };
    let seen = card.draw(Ground::Nothing, &[one]);
    // Each is as wide as the layer, and has its soft edges where it ends.
    seen.is(32, 16, WHITE);
    seen.is(21, 16, [0, seen.at(21, 16)[1], 255, 255]);
    let [_, green, ..] = seen.at(21, 16);
    assert!((128..255).contains(&green), "{green}");
    assert!(seen.at(44, 16)[0] > 250 && seen.at(44, 16)[2] < 5);
    // And none of its edge goes on. All of it is moved by a quarter to the right.
    let wave = wave(Curve::Saw, 0.0, 1.0, 0.0, 0.0);
    let look = |wave| Look {
        blur: 2.0,
        spills: true,
        wave,
        ..Default::default()
    };
    let cuts = Wave {
        goes_on: false,
        ..wave
    };
    let [plain, waved, cut] = [None, Some(wave), Some(cuts)].map(|wave| {
        let one = Layer {
            look: look(wave),
            ..layer(colour(WHITE), place(20.0, 4.0, 24.0, 24.0))
        };
        card.draw(Ground::Nothing, &[one])
    });
    assert!(waved.0 == cut.0);
    waved.is(19, 16, [0; 4]);
    for x in 24..44 {
        waved.is(x, 16, plain.at(x - 6, 16));
    }
}

/// Whether it is blurred or not, so that nothing jumps when a blur begins.
#[test]
fn a_layer_spills_without_a_blur_too() {
    let card = card();
    let card = card.as_ref().unwrap();
    let draw = |look| {
        let one = Layer {
            look: Look {
                spills: true,
                ..look
            },
            ..layer(colour(WHITE), place(20.0, 4.0, 24.0, 24.0))
        };
        card.draw(Ground::Nothing, &[one])
    };
    let apart = Some(Apart {
        right: [0.25, 0.0, -0.25],
        at: Cut::default(),
    });
    let seen = draw(Look {
        apart,
        ..Default::default()
    });
    for x in 0..64 {
        let wanted = match x {
            20..26 => [0, 255, 255, 255],
            26..38 => WHITE,
            38..44 => [255, 255, 0, 255],
            _ => [0; 4],
        };
        seen.is(x, 16, wanted);
    }
    for goes_on in [true, false] {
        // By a quarter to the right.
        let wave = Wave {
            goes_on,
            ..wave(Curve::Saw, 0.0, 1.0, 0.0, 0.0)
        };
        let seen = draw(waves(wave));
        for x in 0..64 {
            let wanted = if (26..44).contains(&x) { WHITE } else { [0; 4] };
            seen.is(x, 16, wanted);
        }
    }
}

/// An edge that lies within a point covers as much of it as without a wave.
#[test]
fn a_wave_that_hardly_moves_leaves_the_edges() {
    let card = card();
    let card = card.as_ref().unwrap();
    let picture = places(card);
    let draw = |look| {
        let one = Layer {
            look,
            ..layer(picture.clone(), place(8.75, 3.25, 31.5, 20.5))
        };
        card.draw(Ground::Nothing, &[one])
    };
    for spills in [false, true] {
        let plain = Look {
            spills,
            ..Default::default()
        };
        let wanted = draw(plain);
        let apart = Some(Apart {
            right: [0.0; 3],
            at: Cut::default(),
        });
        let hardly = |goes_on| {
            Some(Wave {
                goes_on,
                ..wave(Curve::Sine, 30.0, 1e-7, 9.0, 1.0)
            })
        };
        for (wave, apart) in [
            (hardly(true), None),
            (hardly(false), None),
            (None, apart),
            (hardly(false), apart),
        ] {
            let seen = draw(Look {
                wave,
                apart,
                ..plain
            });
            for (x, y) in (0..64).flat_map(|x| (0..32).map(move |y| (x, y))) {
                seen.is(x, y, wanted.at(x, y));
            }
        }
    }
}

#[test]
fn a_wave_without_numbers_changes_nothing() {
    let card = card();
    let card = card.as_ref().unwrap();
    let picture = places(card);
    let draw = |look| {
        let one = Layer {
            look,
            ..layer(picture.clone(), ALL)
        };
        card.draw(Ground::Nothing, &[one])
    };
    let plain = draw(Look::default());
    let good = wave(Curve::Sine, 10.0, 0.3, 5.0, 1.0);
    let no_size = Cut {
        right: 0.0,
        ..Cut::default()
    };
    let no_number = Cut {
        top: f32::NAN,
        ..Cut::default()
    };
    assert!(draw(waves(good)).0 != plain.0);
    for wrong in [
        Wave {
            angle: f32::NAN,
            ..good
        },
        Wave {
            high: f32::INFINITY,
            ..good
        },
        Wave {
            steep: f32::NAN,
            ..good
        },
        Wave {
            along: f64::INFINITY,
            ..good
        },
        Wave {
            at: no_size,
            ..good
        },
        Wave {
            at: no_number,
            ..good
        },
        Wave { high: 0.0, ..good },
    ] {
        assert!(draw(waves(wrong)).0 == plain.0, "{wrong:?}");
    }
    for (right, at) in [
        ([f32::NAN, 0.1, 0.1], Cut::default()),
        ([0.1, 0.1, f32::INFINITY], Cut::default()),
        ([0.1; 3], no_size),
        ([0.1; 3], no_number),
    ] {
        let look = Look {
            apart: Some(Apart { right, at }),
            ..Default::default()
        };
        assert!(draw(look).0 == plain.0, "{right:?} {at:?}");
    }
    // A sine is the same after each round.
    let later = Wave {
        along: 1.0 + 1000.0 * TAU,
        ..good
    };
    assert!(draw(waves(later)).0 == draw(waves(good)).0);
}
