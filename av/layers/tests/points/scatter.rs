//! Points that show their picture from another place, by chance. The chance is the same on every card.

use super::*;

fn scatter(across: f32, down: f32, light: [f32; 2], seed: u32) -> Look {
    Look {
        scatter: Some(Scatter {
            across,
            down,
            grey: [0.0; 2],
            light,
            seed,
        }),
        ..Default::default()
    }
}

fn halves(card: &Card, right: [u8; 4]) -> Picture {
    card.picture(
        CANVAS,
        Form::Opaque,
        |x, _| if x < 32 { BLACK } else { right },
    )
}

/// How much of white is in a column.
fn share(seen: &Seen, x: u32) -> f32 {
    (0..32).map(|y| f32::from(seen.at(x, y)[0])).sum::<f32>() / (32.0 * 255.0)
}

/// Every place within reach is as likely as the others, so an edge in the middle becomes a slope.
#[test]
fn an_edge_is_scattered_as_far_as_it_says() {
    let card = card();
    let card = card.as_ref().unwrap();
    let with = |picture, look| {
        let layers = [Layer {
            look,
            ..layer(picture, ALL)
        }];
        card.draw(Ground::Black, &layers)
    };
    let seen = with(halves(card, WHITE), scatter(16.0, 0.0, [1.0; 2], 7));
    for x in (0..64).filter(|x| !(15..49).contains(x)) {
        seen.is(x, 10, if x < 32 { BLACK } else { WHITE });
    }
    for from in [16, 20, 24, 28, 32, 36, 40, 44] {
        let share = (from..from + 4).map(|x| share(&seen, x)).sum::<f32>() / 4.0;
        let wanted = (from as f32 + 2.0 - 16.0) / 32.0;
        assert!((share - wanted).abs() < 0.12, "{from}: {share} {wanted}");
    }
    // The points lie by themselves: one is not as the one beside it.
    let points = (1..32).filter(|y| seen.at(32, *y)[0].abs_diff(seen.at(32, *y - 1)[0]) > 100);
    assert!((8..24).contains(&points.count()));

    // Down, and not across.
    let down = scatter(0.0, 8.0, [1.0; 2], 7);
    let plain = with(halves(card, WHITE), Look::default());
    assert!(with(halves(card, WHITE), down).0 == plain.0);
    let floor = card.picture(
        CANVAS,
        Form::Opaque,
        |_, y| if y < 16 { BLACK } else { WHITE },
    );
    let seen = with(floor, down);
    for (y, wanted) in [(6, 0.0), (10, 0.16), (16, 0.53), (21, 0.84), (25, 1.0)] {
        let share = (0..64).map(|x| f32::from(seen.at(x, y)[0])).sum::<f32>() / (64.0 * 255.0);
        assert!((share - wanted).abs() < 0.15, "{y}: {share}");
    }
}

/// The place that a point comes from is taken within the layer, and only then is a part of the way to there gone. So
/// with a reach of a quarter of the layer a point comes from no nearer to an edge than half as far as it lies itself.
/// The pictures of Arena are like that.
#[test]
fn near_an_edge_the_points_go_less_far() {
    let card = card();
    let card = card.as_ref().unwrap();
    let of = |look, is_white: &dyn Fn(u32, u32) -> bool| {
        let picture = card.picture(CANVAS, Form::Opaque, |x, y| {
            if is_white(x, y) { WHITE } else { BLACK }
        });
        let layers = [Layer {
            look,
            ..layer(picture, ALL)
        }];
        card.draw(Ground::Black, &layers)
    };
    let (across, down) = (
        scatter(16.0, 0.0, [1.0; 2], 7),
        scatter(0.0, 8.0, [1.0; 2], 7),
    );
    let all = |from: [u32; 2], to: [u32; 2]| {
        (from[1]..to[1]).flat_map(move |y| (from[0]..to[0]).map(move |x| (x, y)))
    };
    // Four points at the edge are white. What lies ten points away can see them if it goes 16 from here.
    let left = of(across, &|x, _| x < 4);
    let right = of(across, &|x, _| x >= 60);
    let top = of(down, &|_, y| y < 4);
    let bottom = of(down, &|_, y| y >= 28);
    for (seen, from, to) in [
        (&left, [10, 0], [64, 32]),
        (&right, [0, 0], [54, 32]),
        (&top, [0, 10], [64, 32]),
        (&bottom, [0, 0], [64, 22]),
    ] {
        for (x, y) in all(from, to) {
            seen.is(x, y, BLACK);
        }
    }
    // Nearer than that some do.
    let share = (5..7).map(|x| share(&left, x)).sum::<f32>() / 2.0;
    assert!((share - 0.42).abs() < 0.15, "{share}");
}

/// By the same chance as it is lighter, and it stays as light as it was by that.
#[test]
fn a_point_loses_a_part_of_its_colour() {
    let card = card();
    let card = card.as_ref().unwrap();
    let of = |form, point, grey, light| {
        let picture = card.picture([4, 4], form, |_, _| point);
        let layers = [Layer {
            look: Look {
                scatter: Some(Scatter {
                    across: 0.0,
                    down: 0.0,
                    grey,
                    light,
                    seed: 4,
                }),
                ..Default::default()
            },
            ..layer(picture, ALL)
        }];
        card.draw(Ground::Nothing, &layers)
    };
    let red = [200, 0, 0, 255];
    of(Form::Opaque, red, [0.0; 2], [1.0; 2]).is(20, 10, red);
    of(Form::Opaque, red, [1.0; 2], [1.0; 2]).is(20, 10, [60, 60, 60, 255]);
    of(Form::Opaque, red, [0.5; 2], [1.0; 2]).is(20, 10, [130, 30, 30, 255]);
    // Less than none is none, and more than all is all.
    of(Form::Opaque, red, [-1.0; 2], [1.0; 2]).is(20, 10, red);
    of(Form::Opaque, red, [9.0; 2], [1.0; 2]).is(20, 10, [60, 60, 60, 255]);
    let seen = of(Form::Opaque, red, [0.2, 0.4], [1.0; 2]);
    let green: Vec<u8> = seen.0.iter().map(|point| point[1]).collect();
    let (least, most) = (*green.iter().min().unwrap(), *green.iter().max().unwrap());
    assert!(
        (12..=13).contains(&least) && (23..=24).contains(&most),
        "{least} {most}"
    );
    let seen = of(Form::Opaque, [100, 0, 0, 255], [0.0, 1.0], [1.0, 2.0]);
    for [red, green, ..] in &seen.0 {
        // A chance of c: the light is 1 + c, and green is 0.3 of red's and c of that.
        let chance = (f32::from(*red) + 7.0 / 3.0 * f32::from(*green)) / 100.0 - 1.0;
        let wanted = 30.0 * chance * (1.0 + chance);
        assert!((f32::from(*green) - wanted).abs() < 3.0, "{red} {green}");
    }
}

/// What covers a half covers a quarter.
#[test]
fn soft_edges_become_narrower() {
    let card = card();
    let card = card.as_ref().unwrap();
    for (covers, wanted) in [
        (255, [200, 100, 0, 255]),
        (128, [50, 25, 0, 64]),
        (26, [2, 1, 0, 3]),
    ] {
        let picture = card.picture([4, 4], Form::Straight, |_, _| [200, 100, 0, covers]);
        let layers = [Layer {
            look: scatter(3.0, 3.0, [1.0; 2], 1),
            ..layer(picture, ALL)
        }];
        card.draw(Ground::Nothing, &layers).is(20, 10, wanted);
    }
}

/// The light around a thing is scattered with it, and a vignette comes before.
#[test]
fn a_scattered_layer_keeps_its_light() {
    let card = card();
    let card = card.as_ref().unwrap();
    let with = |picture, look| {
        let layers = [Layer {
            look,
            ..layer(picture, ALL)
        }];
        card.draw(Ground::Nothing, &layers).at(20, 10)
    };
    let line = || {
        card.picture(
            CANVAS,
            Form::Straight,
            |x, _| {
                if x >= 21 { WHITE } else { [0; 4] }
            },
        )
    };
    let shines = Look {
        bloom: Some(Bloom {
            from: 0.0,
            knee: 0.0,
            blur: 6.0,
            share: 1.0,
        }),
        ..Default::default()
    };
    let [light, _, _, covers] = with(line(), shines);
    assert!(
        (40..200).contains(&light) && covers == light,
        "{light} {covers}"
    );
    for times in [0.5, 1.0, 2.0] {
        let look = Look {
            bloom: shines.bloom,
            ..scatter(0.0, 0.0, [times; 2], 1)
        };
        let [seen, _, _, covers] = with(line(), look);
        let part = f32::from(light) / 255.0;
        let wanted = 255.0 * part * part * times.min(1.0);
        assert!(
            (f32::from(seen) - wanted).abs() < 2.0,
            "{times}: {seen} {wanted}"
        );
        assert!((f32::from(covers) - 255.0 * part * part).abs() < 2.0);
    }
    let look = Look {
        vignette: Some(Vignette {
            rim: Rim::Oval {
                from: 0.0,
                to: 0.01,
            },
            at: Cut::default(),
            share: 0.5,
            clears: false,
        }),
        ..scatter(0.0, 0.0, [1.5; 2], 1)
    };
    let white = card.picture([4, 4], Form::Opaque, |_, _| WHITE);
    assert!(with(white, look)[0].abs_diff(191) <= 1);
}

#[test]
fn the_light_lies_between_two_numbers() {
    let card = card();
    let card = card.as_ref().unwrap();
    for picture in [
        card.picture([4, 4], Form::Opaque, |_, _| [100, 50, 0, 255]),
        colour([100, 50, 0, 255]),
    ] {
        let layers = [Layer {
            look: scatter(0.0, 0.0, [1.2, 1.6], 1),
            ..layer(picture, ALL)
        }];
        let seen = card.draw(Ground::Black, &layers);
        let red: Vec<u8> = seen.0.iter().map(|point| point[0]).collect();
        let (least, most) = (*red.iter().min().unwrap(), *red.iter().max().unwrap());
        assert!(
            (119..=122).contains(&least) && (158..=160).contains(&most),
            "{least} {most}"
        );
        let mean = red.iter().map(|red| f32::from(*red)).sum::<f32>() / red.len() as f32;
        assert!((mean - 140.0).abs() < 1.5, "{mean}");
        // All three numbers of a point are as much lighter.
        assert!(seen.0.iter().all(|[r, g, ..]| (r / 2).abs_diff(*g) <= 1));
    }
    // White is as light as it can be.
    let light = card.picture([4, 4], Form::Opaque, |_, _| [200, 200, 200, 255]);
    let layers = [Layer {
        look: scatter(3.0, 3.0, [3.0, 3.0], 1),
        ..layer(light, ALL)
    }];
    card.draw(Ground::Nothing, &layers).is(20, 10, WHITE);
}

#[test]
fn the_same_number_is_the_same_chance() {
    let card = card();
    let card = card.as_ref().unwrap();
    let seen = |left, seed| {
        let layers = [Layer {
            look: scatter(16.0, 4.0, [0.5, 1.0], seed),
            ..layer(halves(card, WHITE), place(left, 0.0, 64.0, 32.0))
        }];
        card.draw(Ground::Black, &layers)
    };
    let first = seen(0.0, 1);
    assert!(first.0 == seen(0.0, 1).0);
    let other = seen(0.0, 2);
    let changed = first.0.iter().zip(&other.0).filter(|(a, b)| a != b).count();
    assert!(changed > 1000, "{changed}");
    // It goes with its layer.
    let moved = seen(8.0, 1);
    for x in 8..64 {
        for y in 0..32 {
            moved.is(x, y, first.at(x - 8, y));
        }
    }
}

/// Neither beside the part that is shown nor beside its layer.
#[test]
fn nothing_comes_from_beside_the_picture() {
    let card = card();
    let card = card.as_ref().unwrap();
    let picture = card.picture([64, 32], Form::Opaque, |x, _| match x {
        16..48 => GREEN,
        _ => WHITE,
    });
    let layers = [Layer {
        look: scatter(40.0, 40.0, [1.0; 2], 3),
        cut: Cut {
            left: 0.25,
            right: 0.75,
            ..Default::default()
        },
        ..layer(picture, place(8.0, 8.0, 32.0, 16.0))
    }];
    (card.draw(Ground::Black, &layers)).is_only([8, 8, 40, 24], GREEN);
}

#[test]
fn what_is_no_number_scatters_nothing() {
    let card = card();
    let card = card.as_ref().unwrap();
    let of = |look| {
        let layers = [Layer {
            look,
            ..layer(halves(card, [200, 100, 50, 255]), ALL)
        }];
        card.draw(Ground::Black, &layers).0
    };
    let plain = of(Look::default());
    let (nan, far) = (f32::NAN, f32::INFINITY);
    let without_a_number = |grey| Look {
        scatter: Some(Scatter {
            across: 4.0,
            down: 4.0,
            grey,
            light: [1.0; 2],
            seed: 5,
        }),
        ..Default::default()
    };
    for look in [
        scatter(0.0, 0.0, [1.0; 2], 5),
        scatter(-4.0, -4.0, [1.0; 2], 5),
        scatter(nan, 4.0, [1.0; 2], 5),
        scatter(4.0, far, [1.0; 2], 5),
        scatter(4.0, 4.0, [nan, 1.0], 5),
        scatter(4.0, 4.0, [1.0, far], 5),
        without_a_number([nan, 0.5]),
        without_a_number([0.5, far]),
    ] {
        assert!(of(look) == plain, "{look:?}");
    }
    assert!(of(scatter(0.0, 0.0, [-1.0; 2], 5)) == of(scatter(0.0, 0.0, [0.0; 2], 5)));
}

/// Of a blurred picture, a coarse one and a light only what is seen is made, and so much beside it as the points
/// are scattered.
#[test]
fn points_come_from_beside_the_canvas() {
    let card = card();
    let card = card.as_ref().unwrap();
    // White up to 100 points to the left of the canvas. The pictures on the way are made in pieces of 64 points.
    let wall = card.picture(
        [512, 32],
        Form::Opaque,
        |x, _| {
            if x < 220 { WHITE } else { BLACK }
        },
    );
    let bloom = Some(Bloom {
        from: 0.5,
        knee: 0.0,
        blur: 1.0,
        share: 1.0,
    });
    let plain = scatter(200.0, 0.0, [1.0; 2], 9);
    for look in [
        plain,
        Look { blur: 1.0, ..plain },
        Look { bloom, ..plain },
        Look {
            bloom,
            spills: true,
            ..plain
        },
        Look {
            coarse: Some(Coarse {
                across: 2.0,
                down: 0.0,
                step: 1.0,
                width: 1.0,
            }),
            ..plain
        },
    ] {
        let layers = [Layer {
            look,
            ..layer(wall.clone(), place(-320.0, 0.0, 512.0, 32.0))
        }];
        let seen = card.draw(Ground::Black, &layers);
        let share = (0..8).map(|x| share(&seen, x)).sum::<f32>() / 8.0;
        // From 96 of the 400 points around the fourth one.
        assert!((share - 0.24).abs() < 0.07, "{share} {look:?}");
    }
}

/// What is a little beside the canvas comes in by two effects one after the other, and neither alone would need so
/// much of it. The pictures on the way begin at multiples of 64 points of the layer, and the canvas 4 after one.
#[test]
fn two_effects_need_what_both_reach() {
    let card = card();
    let card = card.as_ref().unwrap();
    // White up to so many points beside the canvas. So fine that a light is made in more than one step.
    let wall = |beside: u32| {
        card.picture([8192, 2], Form::Opaque, |x, _| {
            if x < (260 - beside) * 16 {
                WHITE
            } else {
                BLACK
            }
        })
    };
    let bloom = Some(Bloom {
        from: 0.0,
        knee: 0.0,
        blur: 30.0,
        share: 1.0,
    });
    let coarse = Some(Coarse {
        across: 2.0,
        down: 0.0,
        step: 1.0,
        width: 1.0,
    });
    // A blur of 30 is a bell 12 points wide. What is scattered by 30 sees only the light of a white that far away,
    // and never the white.
    for (look, beside, wanted) in [
        (
            Look {
                bloom,
                ..scatter(30.0, 0.0, [1.0; 2], 9)
            },
            31,
            0.05,
        ),
        (
            Look {
                coarse,
                blur: 30.0,
                ..Default::default()
            },
            12,
            0.1,
        ),
    ] {
        let layers = [Layer {
            look,
            ..layer(wall(beside), place(-260.0, 0.0, 512.0, 32.0))
        }];
        let seen = card.draw(Ground::Black, &layers);
        let share = (0..8).map(|x| share(&seen, x)).sum::<f32>() / 8.0;
        assert!((share / wanted - 1.0).abs() < 0.3, "{share} {look:?}");
    }
}
