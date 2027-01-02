//! Points that show their picture from another place, by chance. The chance is the same on every card.

use super::*;

fn scatter(across: f32, down: f32, light: [f32; 2], seed: u32) -> Look {
    Look {
        scatter: Some(Scatter {
            across,
            down,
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

/// As often from every place within reach, so an edge becomes a slope.
#[test]
fn an_edge_is_scattered_as_far_as_it_says() {
    let card = card();
    let card = card.as_ref().unwrap();
    let layers = [Layer {
        look: scatter(16.0, 0.0, [1.0; 2], 7),
        ..layer(halves(card, WHITE), ALL)
    }];
    let seen = card.draw(Ground::Black, &layers);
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
    let layers = [Layer {
        look: scatter(0.0, 8.0, [1.0; 2], 7),
        ..layer(halves(card, WHITE), ALL)
    }];
    let plain = [layer(halves(card, WHITE), ALL)];
    assert!(card.draw(Ground::Black, &layers).0 == card.draw(Ground::Black, &plain).0);
    let floor = card.picture(
        CANVAS,
        Form::Opaque,
        |_, y| if y < 16 { BLACK } else { WHITE },
    );
    let layers = [Layer {
        look: scatter(0.0, 8.0, [1.0; 2], 7),
        ..layer(floor, ALL)
    }];
    let seen = card.draw(Ground::Black, &layers);
    for (y, wanted) in [(6, 0.0), (10, 0.16), (16, 0.53), (21, 0.84), (25, 1.0)] {
        let share = (0..64).map(|x| f32::from(seen.at(x, y)[0])).sum::<f32>() / (64.0 * 255.0);
        assert!((share - wanted).abs() < 0.15, "{y}: {share}");
    }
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
    // White is as light as it can be, and a half covers a half.
    let half = card.picture([4, 4], Form::Straight, |_, _| [200, 200, 200, 128]);
    let layers = [Layer {
        look: scatter(3.0, 3.0, [3.0, 3.0], 1),
        ..layer(half, ALL)
    }];
    card.draw(Ground::Nothing, &layers).is(20, 10, [128; 4]);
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
    for look in [
        scatter(0.0, 0.0, [1.0; 2], 5),
        scatter(-4.0, -4.0, [1.0; 2], 5),
        scatter(nan, 4.0, [1.0; 2], 5),
        scatter(4.0, far, [1.0; 2], 5),
        scatter(4.0, 4.0, [nan, 1.0], 5),
        scatter(4.0, 4.0, [1.0, far], 5),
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
