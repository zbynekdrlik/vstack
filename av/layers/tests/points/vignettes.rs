//! What a vignette takes away: its two shapes, where they lie, and a layer that is clear there and not dark.

use super::*;

fn clears(from: f32, to: f32, share: f32) -> Option<Vignette> {
    Some(Vignette {
        rim: Rim::Oval { from, to },
        at: Cut::default(),
        share,
        clears: true,
    })
}

#[test]
fn what_is_under_a_clear_vignette_is_seen() {
    let card = card();
    let card = card.as_ref().unwrap();
    let look = Look {
        vignette: clears(0.5, 1.0, 0.5),
        ..Default::default()
    };
    let one = looks([200, 100, 0, 255], look);
    let seen = card.draw(Ground::Black, &[flat(BLUE), one.clone()]);
    seen.is(32, 16, [200, 100, 0, 255]);
    seen.is(47, 16, [200, 100, 0, 255]);
    seen.is(0, 0, [100, 50, 128, 255]);
    // All four numbers are less.
    let seen = card.draw(Ground::Nothing, &[one]);
    seen.is(0, 0, [100, 50, 0, 128]);
    // Three quarters of the way to the side it is a half of the way from one number to the other.
    let [red, _, _, covers] = seen.at(56, 16);
    assert!((185..195).contains(&covers), "{covers}");
    assert!(red.abs_diff((u32::from(covers) * 200 / 255) as u8) <= 1);
    // More than all of it cannot be taken away.
    let look = Look {
        vignette: clears(-2.0, -1.0, 2.0),
        ..Default::default()
    };
    (card.draw(Ground::Black, &[flat(BLUE), looks(WHITE, look)])).is(20, 10, BLUE);
}

/// The light that a layer has of its own is taken away with it.
#[test]
fn a_clear_vignette_comes_after_the_light_and_before_the_scatter() {
    let card = card();
    let card = card.as_ref().unwrap();
    let bloom = Some(Bloom {
        from: 0.1,
        knee: 0.0,
        blur: 0.0,
        share: 1.0,
    });
    let scatter = Some(Scatter {
        across: 0.0,
        down: 0.0,
        grey: [0.0; 2],
        light: [1.0; 2],
        seed: 0,
    });
    let with = |bloom, scatter, vignette| {
        let look = Look {
            bloom,
            scatter,
            vignette,
            ..Default::default()
        };
        card.draw(Ground::Nothing, &[looks([102, 102, 102, 255], look)])
            .at(9, 9)
    };
    // It is the same everywhere: a half.
    let half = clears(-2.0, -1.0, 0.5);
    let [lit, _, _, all] = with(bloom, None, None);
    assert!(lit > 150 && all == 255, "{lit} {all}");
    let [left, _, _, covers] = with(bloom, None, half);
    assert!(left.abs_diff(lit / 2) <= 1 && covers.abs_diff(128) <= 1);
    // What covers a half covers a quarter after the scatter.
    let [left, _, _, covers] = with(None, scatter, half);
    assert!(
        left.abs_diff(26) <= 1 && covers.abs_diff(64) <= 1,
        "{left} {covers}"
    );
}

#[test]
fn a_shadow_has_the_shape_that_a_clear_vignette_leaves() {
    let card = card();
    let card = card.as_ref().unwrap();
    for (vignette, share) in [
        (clears(-2.0, -1.0, 0.75), 64),
        (
            clears(-2.0, -1.0, 0.75).map(|one| Vignette {
                clears: false,
                ..one
            }),
            255,
        ),
    ] {
        let look = Look {
            vignette,
            shadow: shadow(0.0, [1.0; 3]).map(|one| Shadow { right: 32.0, ..one }),
            ..Default::default()
        };
        let one = Layer {
            look,
            ..layer(colour(RED), place(8.0, 8.0, 16.0, 16.0))
        };
        (card.draw(Ground::Nothing, &[one])).is(48, 16, [share; 4]);
    }
}

/// An oval and one with the corners, over all of their layer.
const RIMS: [Rim; 2] = [
    Rim::Oval { from: 0.3, to: 1.2 },
    Rim::Corners {
        power: 0.6,
        less: 0.1,
        steep: 1.76,
    },
];

/// What is left at the middle of a point of the canvas, in a vignette with corners that lies there.
fn left([power, less, steep]: [f32; 3], lies: Place, x: u32, y: u32) -> f32 {
    let inside = |at: u32, first: f32, long: f32| {
        let far = (at as f32 + 0.5 - first) / long * 2.0 - 1.0;
        (1.0 - far * far).max(0.0)
    };
    let inside = inside(x, lies.left, lies.width) * inside(y, lies.top, lies.height);
    ((inside.powf(power) - less) * steep).clamp(0.0, 1.0)
}

/// With the numbers of clips, steep and flat ones, and those at the ends of Arena's sliders.
#[test]
fn a_vignette_with_corners_is_as_it_is_in_arena() {
    let card = card();
    let card = card.as_ref().unwrap();
    for numbers in [
        [0.6, 0.0, 1.76],
        [0.792, 0.135, 2.068],
        [2.0, 0.0, 1.0],
        [0.1, 0.5, 44.0],
        [0.0, 0.25, 1.0],
        [1.0, -0.25, 0.8],
        [0.6, 0.0, 0.0],
    ] {
        let [power, less, steep] = numbers;
        for (share, clears) in [(1.0, false), (0.476, false), (1.0, true), (0.476, true)] {
            let vignette = Some(Vignette {
                rim: Rim::Corners { power, less, steep },
                at: Cut::default(),
                share,
                clears,
            });
            let look = Look {
                vignette,
                ..Default::default()
            };
            let lies = place(8.0, 4.0, 40.0, 24.0);
            let one = Layer {
                look,
                ..layer(colour(WHITE), lies)
            };
            let seen = card.draw(Ground::Nothing, &[one]);
            for y in 4..28 {
                for x in 8..48 {
                    let gone = 1.0 - left(numbers, lies, x, y);
                    let stays = ((1.0 - gone * share) * 255.0).round() as u8;
                    let covers = if clears { stays } else { 255 };
                    seen.is(x, y, [stays, stays, stays, covers]);
                }
            }
        }
    }
}

/// The same as a larger layer with this vignette of which only a part is there.
#[test]
fn a_vignette_can_be_larger_than_its_layer() {
    let card = card();
    let card = card.as_ref().unwrap();
    let whole = place(8.0, 4.0, 48.0, 24.0);
    let part = place(32.0, 12.0, 24.0, 16.0);
    let lies = Cut {
        left: -1.0,
        top: -0.5,
        right: 1.0,
        bottom: 1.0,
    };
    for rim in RIMS {
        for clears in [false, true] {
            let draw = |place: Place, at: Cut, blur: f32, spills: bool| {
                let vignette = Some(Vignette {
                    rim,
                    at,
                    share: 0.9,
                    clears,
                });
                let look = Look {
                    vignette,
                    blur,
                    spills,
                    ..Default::default()
                };
                let one = Layer {
                    look,
                    ..layer(colour(WHITE), place)
                };
                card.draw(Ground::Nothing, &[one])
            };
            let wanted = draw(whole, Cut::default(), 0.0, false);
            let seen = draw(part, lies, 0.0, false);
            let spilt = draw(part, lies, 2.0, true);
            let upside_down = draw(
                Place {
                    turn: 180.0,
                    ..part
                },
                lies,
                0.0,
                false,
            );
            // Which of its sides is the left one is the same to it.
            let mirrored = Cut {
                left: lies.right,
                right: lies.left,
                ..lies
            };
            assert!(draw(part, mirrored, 0.0, false).0 == seen.0);
            for y in 12..28 {
                for x in 32..56 {
                    seen.is(x, y, wanted.at(x, y));
                    // It turns with its layer, around the middle of that.
                    upside_down.is(87 - x, 39 - y, wanted.at(x, y));
                    if (36..52).contains(&x) && (16..24).contains(&y) {
                        spilt.is(x, y, wanted.at(x, y));
                    }
                }
            }
            assert!(wanted.at(32, 20) != wanted.at(54, 20));
        }
    }
}

/// Also beyond two of its sides, where both numbers are less than nothing.
#[test]
fn nothing_is_left_outside_of_a_vignette() {
    let card = card();
    let card = card.as_ref().unwrap();
    for rim in [
        Rim::Oval { from: 0.0, to: 1.0 },
        Rim::Corners {
            power: 1.0,
            less: 0.0,
            steep: 4.0,
        },
    ] {
        let vignette = Some(Vignette {
            rim,
            at: Cut {
                left: 0.25,
                top: 0.25,
                right: 0.5,
                bottom: 0.75,
            },
            share: 1.0,
            clears: true,
        });
        let look = Look {
            vignette,
            ..Default::default()
        };
        let seen = card.draw(Ground::Nothing, &[looks(WHITE, look)]);
        assert!(seen.at(24, 16)[3] > 200);
        for y in 0..32 {
            for x in 0..64 {
                if !(16..32).contains(&x) || !(8..24).contains(&y) {
                    seen.is(x, y, [0; 4]);
                }
            }
        }
    }
}

/// Also when the middle of a point lies on it.
#[test]
fn a_vignette_of_no_size_leaves_nothing() {
    let card = card();
    let card = card.as_ref().unwrap();
    for rim in RIMS {
        for (left, width) in [(0.5, 32.0), (0.5, 33.0), (0.50001, 33.0), (2.0, 32.0)] {
            let vignette = Some(Vignette {
                rim,
                at: Cut {
                    left,
                    right: left,
                    ..Cut::default()
                },
                share: 1.0,
                clears: true,
            });
            let look = Look {
                vignette,
                ..Default::default()
            };
            let one = Layer {
                look,
                ..layer(colour(WHITE), place(8.0, 4.0, width, 24.0))
            };
            let seen = card.draw(Ground::Nothing, &[one]);
            assert!(seen.0.iter().all(|one| *one == [0; 4]), "{rim:?} {width}");
        }
    }
}

/// With a power of 0 there is the same everywhere: Arena's vignette with no roundness has no shape.
#[test]
fn a_vignette_without_a_power_has_no_sides() {
    let card = card();
    let card = card.as_ref().unwrap();
    let vignette = Some(Vignette {
        rim: Rim::Corners {
            power: 0.0,
            less: 0.25,
            steep: 1.0,
        },
        at: Cut {
            left: 0.25,
            top: 0.25,
            right: 0.5,
            bottom: 0.75,
        },
        share: 1.0,
        clears: false,
    });
    let look = Look {
        vignette,
        ..Default::default()
    };
    let seen = card.draw(Ground::Nothing, &[looks(WHITE, look)]);
    seen.is_only([0, 0, 64, 32], [191, 191, 191, 255]);
}

/// The light and the shadow of a layer have the same shape as the layer.
#[test]
fn a_shadow_and_a_light_have_the_corners_too() {
    let card = card();
    let card = card.as_ref().unwrap();
    let with = |clears: bool, bloom: Option<Bloom>| {
        let look = Look {
            vignette: Some(Vignette {
                rim: RIMS[1],
                at: Cut {
                    left: -0.5,
                    ..Cut::default()
                },
                share: 1.0,
                clears,
            }),
            shadow: shadow(0.0, [1.0; 3]).map(|one| Shadow { right: 32.0, ..one }),
            bloom,
            ..Default::default()
        };
        let one = Layer {
            look,
            ..layer(colour([102, 102, 102, 255]), place(4.0, 4.0, 24.0, 24.0))
        };
        card.draw(Ground::Nothing, &[one])
    };
    let seen = with(true, None);
    for y in 4..28 {
        for x in 4..28 {
            seen.is(x + 32, y, [seen.at(x, y)[3]; 4]);
        }
    }
    let bloom = Some(Bloom {
        from: 0.1,
        knee: 0.0,
        blur: 0.0,
        share: 1.0,
    });
    let (dark, lit) = (with(false, None), with(false, bloom));
    let [most, ..] = lit.at(14, 16);
    assert!(most > 150, "{most}");
    for (x, y) in [(4, 4), (8, 6), (26, 16), (20, 26)] {
        let wanted = f32::from(dark.at(x, y)[0]) / 102.0 * f32::from(most);
        let [light, ..] = lit.at(x, y);
        assert!((f32::from(light) - wanted).abs() < 3.0, "{light} {wanted}");
    }
}
