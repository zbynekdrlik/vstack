//! What is spread goes on beyond the edges of its layer, when that spills.

use super::*;
use layers::{Mask, MaskBy};

/// In the middle of the canvas, with as much room on every side as it is wide.
const HERE: Place = Place {
    left: 24.0,
    top: 8.0,
    width: 16.0,
    height: 16.0,
    turn: 0.0,
};

/// A picture with a light and a dark part, which covers everything.
fn uneven(x: u32, y: u32) -> [u8; 4] {
    match (x < 6, y < 10) {
        (true, _) => WHITE,
        (_, true) => [200, 40, 0, 255],
        _ => [0, 30, 90, 255],
    }
}

fn blur(blur: f32) -> Look {
    Look {
        blur,
        spills: true,
        ..Default::default()
    }
}

fn light(blur: f32) -> Look {
    Look {
        bloom: Some(Bloom {
            from: 0.3,
            knee: 0.1,
            blur,
            share: 0.8,
        }),
        spills: true,
        ..Default::default()
    }
}

fn coarse() -> Look {
    Look {
        coarse: Some(Coarse {
            across: 4.0,
            down: 2.0,
            step: 2.0,
            width: 0.5,
        }),
        spills: true,
        ..Default::default()
    }
}

/// So much can two ways to the same picture be apart: in one of them it was stored with 8 bits.
#[track_caller]
fn same(one: &Seen, other: &Seen, what: &str) {
    for y in 0..CANVAS[1] {
        for x in 0..CANVAS[0] {
            let (a, b) = (one.at(x, y), other.at(x, y));
            let near = a.iter().zip(b).all(|(a, b)| a.abs_diff(b) <= 2);
            assert!(near, "{what}: ({x}, {y}) is {a:?} and not {b:?}");
        }
    }
}

/// It looks as if its picture had much room around it in which there is nothing.
#[test]
fn what_spills_is_as_with_nothing_around_the_picture() {
    let card = card();
    let card = card.as_ref().unwrap();
    let small = card.picture([16, 16], Form::Opaque, uneven);
    let roomy = card.picture([64, 32], Form::Multiplied, |x, y| {
        match (24..40).contains(&x) && (8..24).contains(&y) {
            true => uneven(x - 24, y - 8),
            false => [0; 4],
        }
    });
    let coloured = Look {
        hue: 120.0,
        brightness: 0.8,
        ..blur(3.0)
    };
    for (what, look) in [
        ("blurred", blur(4.0)),
        ("blurred and coloured", coloured),
        ("coarse", coarse()),
        ("shining", light(4.0)),
        (
            "blurred and shining",
            Look {
                blur: 2.0,
                ..light(3.0)
            },
        ),
        (
            "all of it",
            Look {
                blur: 2.0,
                bloom: light(2.0).bloom,
                ..coarse()
            },
        ),
    ] {
        for turn in [0.0, 30.0] {
            for ground in [Ground::Black, Ground::Nothing] {
                let with = |picture: &Picture, place, spills| Layer {
                    look: Look { spills, ..look },
                    share: Share::of(3, 4),
                    ..layer(picture.clone(), Place { turn, ..place })
                };
                let wanted = card.draw(ground, &[flat(BLUE), with(&roomy, ALL, false)]);
                let seen = card.draw(ground, &[flat(BLUE), with(&small, HERE, true)]);
                same(&seen, &wanted, &format!("{what}, turned by {turn}"));
                let inside = card.draw(ground, &[flat(BLUE), with(&small, HERE, false)]);
                let apart = (22..24).any(|x| seen.at(x, 12) != inside.at(x, 12));
                assert!(apart || turn != 0.0, "{what} ends at its edge");
            }
        }
    }
}

/// Inside of it a layer is as it would be without spilling, in every fine line, whatever the lengths are.
#[test]
fn what_spills_is_as_sharp_as_it_was() {
    let card = card();
    let card = card.as_ref().unwrap();
    let board = card.picture([16, 16], Form::Opaque, |x, y| match (x + y) % 2 {
        0 => [120, 120, 120, 255],
        _ => BLACK,
    });
    // Its light begins above what is there, so nothing of the picture changes.
    let dark = |blur| Look {
        bloom: light(blur).bloom.map(|one| Bloom {
            from: 0.9,
            knee: 0.0,
            ..one
        }),
        ..light(blur)
    };
    let grid = |step| Look {
        coarse: Some(Coarse {
            across: step,
            down: 0.0,
            step,
            width: 1.0,
        }),
        ..coarse()
    };
    for (what, look, far) in [
        ("a light of 4.5", dark(4.5), 0),
        ("a light of 0.5", dark(0.5), 0),
        ("a light of 2.25", dark(2.25), 0),
        ("a blur of 0.5", blur(0.5), 1),
        ("a blur of 1.3", blur(1.3), 2),
        ("a grid of 2.25", grid(2.25), 3),
        ("a grid of 1.1", grid(1.1), 2),
    ] {
        // A point of the target is so many of the canvas, and one of the picture.
        for grain in [1.0, 1.0 / 2.0, 1.0 / 3.0, 1.0 / 5.0, 1.0 / 7.0, 1.5] {
            let far = (far as f32 / grain).ceil() as u32;
            if far > 7 {
                continue;
            }
            let window = Window {
                from: [0.0, 0.0, 64.0 * grain, 32.0 * grain],
                to: [0.0, 0.0, 64.0, 32.0],
            };
            let at = place(24.0 * grain, 8.0 * grain, 16.0 * grain, 16.0 * grain);
            let [inside, spilt] = [false, true].map(|spills| {
                let one = Layer {
                    look: Look { spills, ..look },
                    ..layer(board.clone(), at)
                };
                card.windows(Ground::Nothing, &[(window, &[one])])
            });
            for y in 8 + far..24 - far {
                for x in 24 + far..40 - far {
                    let (a, b) = (inside.at(x, y), spilt.at(x, y));
                    let near = a.iter().zip(b).all(|(a, b)| a.abs_diff(b) <= 1);
                    assert!(near, "{what}, {grain}: ({x}, {y}) is {b:?} and not {a:?}");
                }
            }
        }
    }
}

/// The edges of the picture are scattered as all of it: some of its points lie beyond them, and some of those inside
/// are not there.
#[test]
fn what_spills_is_scattered_beyond_its_edges() {
    let card = card();
    let card = card.as_ref().unwrap();
    let one = Layer {
        look: Look {
            scatter: Some(Scatter {
                across: 4.0,
                down: 0.0,
                grey: [0.0; 2],
                light: [1.0; 2],
                seed: 4,
            }),
            ..light(8.0)
        },
        ..layer(colour([60, 60, 60, 255]), HERE)
    };
    let seen = card.draw(Ground::Nothing, &[one]);
    let count = |from: u32| {
        let points = (from..from + 3).flat_map(|x| (8..24).map(move |y| (x, y)));
        points.filter(|(x, y)| seen.at(*x, *y)[3] > 200).count()
    };
    // Of 48 points: a fifth of those before the edge, and as many are missing behind it.
    let (before, behind) = (count(21), count(24));
    assert!((4..18).contains(&before), "{before}");
    assert!((30..44).contains(&behind), "{behind}");
}

/// The same number is the same chance, also when there is more around the layer.
#[test]
fn what_spills_is_scattered_as_it_was() {
    let card = card();
    let card = card.as_ref().unwrap();
    let [inside, spilt] = [0.0, 5.0].map(|blur| {
        let look = Look {
            scatter: Some(Scatter {
                across: 0.0,
                down: 0.0,
                grey: [0.0; 2],
                light: [0.2, 1.0],
                seed: 4,
            }),
            ..light(blur)
        };
        let one = Layer {
            look: Look {
                bloom: look.bloom.map(|one| Bloom {
                    from: 0.9,
                    knee: 0.0,
                    ..one
                }),
                ..look
            },
            ..layer(colour([150, 150, 150, 255]), HERE)
        };
        card.draw(Ground::Nothing, &[one])
    });
    for y in 8..24 {
        for x in 24..40 {
            spilt.is(x, y, inside.at(x, y));
        }
    }
    assert!(inside.at(30, 12) != inside.at(31, 12));
}

/// On every side, and a half of it is there where the edge was.
#[test]
fn a_blur_goes_as_far_beyond_as_it_says() {
    let card = card();
    let card = card.as_ref().unwrap();
    let white = card.picture([4, 4], Form::Opaque, |_, _| WHITE);
    for picture in [white, colour(WHITE)] {
        let one = Layer {
            look: blur(6.0),
            ..layer(picture.clone(), HERE)
        };
        let seen = card.draw(Ground::Nothing, &[one]);
        for far in 0..9 {
            let sides = [
                (23 - far, 16),
                (40 + far, 16),
                (32, 7_u32.wrapping_sub(far)),
                (32, 24 + far),
            ];
            let covers = sides
                .into_iter()
                .filter(|(_, y)| *y < 32)
                .map(|(x, y)| seen.at(x, y)[3]);
            for covers in covers {
                let wanted = match far {
                    0 => 90..128,
                    3 => 3..40,
                    7.. => 0..1,
                    _ => 0..128,
                };
                assert!(wanted.contains(&covers), "{far}: {covers}");
            }
        }
        seen.is(32, 16, WHITE);
    }
}

#[test]
fn nothing_goes_beyond_without_a_word() {
    let card = card();
    let card = card.as_ref().unwrap();
    let white = card.picture([4, 4], Form::Opaque, |_, _| WHITE);
    for look in [blur(6.0), coarse(), Look::default()] {
        for picture in [white.clone(), colour(WHITE)] {
            let one = Layer {
                look: Look {
                    spills: false,
                    ..look
                },
                ..layer(picture, HERE)
            };
            card.draw(Ground::Black, &[one])
                .is_only([24, 8, 40, 24], WHITE);
        }
    }
    // And with nothing that is spread there is nothing that could.
    let one = looks(
        WHITE,
        Look {
            spills: true,
            ..Default::default()
        },
    );
    let one = Layer { place: HERE, ..one };
    card.draw(Ground::Black, &[one])
        .is_only([24, 8, 40, 24], WHITE);
}

#[test]
fn a_soft_edge_ends_where_it_did() {
    let card = card();
    let card = card.as_ref().unwrap();
    let look = Look {
        soft: [8.0, 0.0, 0.0, 0.0],
        ..blur(4.0)
    };
    let one = Layer {
        look,
        ..layer(colour(WHITE), HERE)
    };
    let seen = card.draw(Ground::Nothing, &[one]);
    for x in 0..24 {
        seen.is(x, 16, [0; 4]);
    }
    // The blur takes nothing away any more here, and it is a half and a sixteenth of the way.
    seen.is(28, 16, [143; 4]);
    assert!(seen.at(41, 16)[3] > 40, "{:?}", seen.at(41, 16));
}

/// Its middle and its sides are those of the layer.
#[test]
fn a_vignette_is_as_large_as_it_was() {
    let card = card();
    let card = card.as_ref().unwrap();
    for clears in [false, true] {
        let vignette = Some(Vignette {
            rim: Rim::Oval { from: 0.0, to: 2.0 },
            at: Cut::default(),
            share: 1.0,
            clears,
        });
        let with = |look| Layer {
            look: Look { vignette, ..look },
            ..layer(colour(WHITE), place(12.0, 4.0, 40.0, 24.0))
        };
        let plain = card.draw(Ground::Black, &[with(Look::default())]);
        let spilt = card.draw(Ground::Black, &[with(blur(3.0))]);
        for x in 16..48 {
            spilt.is(x, 16, plain.at(x, 16));
        }
        let [beside, ..] = spilt.at(52, 16);
        // Beyond its side it goes on: a little less than a half of a half.
        assert!((40..64).contains(&beside), "{beside}");
    }
}

/// A mask ends where it says. Where that is at the side of the layer, it goes on.
#[test]
fn a_mask_lets_through_what_spills() {
    let card = card();
    let card = card.as_ref().unwrap();
    let with = |mask| Layer {
        look: blur(4.0),
        mask,
        ..layer(colour(WHITE), HERE)
    };
    let mask = |picture, at, inverted| {
        Some(Mask {
            picture,
            at,
            by: MaskBy::Light,
            inverted,
        })
    };
    let free = card.draw(Ground::Nothing, &[with(None)]);
    let all = mask(colour(WHITE), Cut::default(), false);
    same(&card.draw(Ground::Nothing, &[with(all)]), &free, "white");
    let right = Cut {
        left: 0.5,
        ..Cut::default()
    };
    let half = card.draw(Ground::Nothing, &[with(mask(colour(WHITE), right, false))]);
    let other = card.draw(Ground::Nothing, &[with(mask(colour(WHITE), right, true))]);
    for x in 0..64 {
        let (left, right) = match x < 32 {
            true => (free.at(x, 16), [0; 4]),
            false => ([0; 4], free.at(x, 16)),
        };
        half.is(x, 16, right);
        other.is(x, 16, left);
    }
}

/// Of a layer that lies beside the canvas its blur is seen.
#[test]
fn what_spills_comes_from_beside_the_canvas() {
    let card = card();
    let card = card.as_ref().unwrap();
    for (look, far) in [(blur(8.0), 3), (light(8.0), 3), (coarse(), 2)] {
        let one = |spills| Layer {
            look: Look { spills, ..look },
            ..layer(colour(WHITE), place(-20.0, 0.0, 20.0, 32.0))
        };
        let seen = card.draw(Ground::Black, &[one(true)]);
        for x in 0..far {
            assert!(seen.at(x, 16)[0] > 4, "{x}: {:?}", seen.at(x, 16));
        }
        seen.is(20, 16, BLACK);
        card.draw(Ground::Black, &[one(false)])
            .is_only([0; 4], BLACK);
    }
}

/// What lies around it in the picture where its light is made does not shine.
#[test]
fn a_colour_shines_beyond_its_edges_as_a_picture_does() {
    let card = card();
    let card = card.as_ref().unwrap();
    let white = card.picture([16, 16], Form::Opaque, |_, _| WHITE);
    for look in [
        light(3.0),
        Look {
            blur: 2.0,
            ..light(3.0)
        },
    ] {
        let [flat, points] = [colour(WHITE), white.clone()].map(|picture| {
            let one = Layer {
                look,
                ..layer(picture, HERE)
            };
            card.draw(Ground::Black, &[one])
        });
        same(&flat, &points, "a colour");
        assert!(
            (30..120).contains(&flat.at(23, 16)[0]),
            "{:?}",
            flat.at(23, 16)
        );
    }
}

/// Its light goes over the shadow, but that has none of its own.
#[test]
fn a_shadow_does_not_shine() {
    let card = card();
    let card = card.as_ref().unwrap();
    let with = |shadow| {
        let one = Layer {
            look: Look {
                shadow,
                ..light(8.0)
            },
            ..layer(colour(RED), HERE)
        };
        card.draw(Ground::Black, &[one])
    };
    let fall = shadow(0.0, [0.0, 1.0, 0.0]).map(|one| Shadow { right: 12.0, ..one });
    let (without, under) = (with(None), with(fall));
    for (one, other) in without.0.iter().zip(&under.0) {
        assert!(one[0].abs_diff(other[0]) <= 1, "{one:?} {other:?}");
    }
    // Beside the layer, where only the shadow is under its light.
    assert!(under.at(40, 16)[1] > 100 && without.at(40, 16)[0] > 4);
}

/// A line of one point in a picture that is shown much smaller: its light is as strong as without spilling.
#[test]
fn a_thin_line_shines_beyond_its_picture() {
    let card = card();
    let card = card.as_ref().unwrap();
    let line = card.picture([1024, 32], Form::Opaque, |x, _| {
        if x == 520 { WHITE } else { BLACK }
    });
    let one = |spills| Layer {
        look: Look {
            spills,
            bloom: Some(Bloom {
                from: 0.9,
                knee: 0.0,
                // So far that it is made in two steps.
                blur: 12.0,
                share: 800.0,
            }),
            ..Default::default()
        },
        ..layer(line.clone(), ALL)
    };
    let [inside, spilt] = [false, true].map(|spills| card.draw(Ground::Black, &[one(spills)]));
    for x in 0..64 {
        spilt.is(x, 16, inside.at(x, 16));
    }
    let bright = inside.at(34, 16);
    assert!((100..200).contains(&bright[0]), "{bright:?}");
}
