//! A light that goes round the middle of a layer.

use super::*;

const MIDDLE: [f32; 2] = [0.5; 2];

fn sweep(angle: f32, power: f32, least: f32) -> Option<Sweep> {
    Some(Sweep {
        angle,
        power,
        least,
        middle: MIDDLE,
    })
}

fn swept(sweep: Option<Sweep>) -> Look {
    Look {
        sweep,
        ..Default::default()
    }
}

/// How far a point of the canvas is behind the front edge, in parts of the circle, when the light goes around the
/// middle of that place.
fn way(angle: f32, around: Place, x: u32, y: u32) -> f32 {
    let right = x as f32 + 0.5 - around.left - around.width / 2.0;
    let down = y as f32 + 0.5 - around.top - around.height / 2.0;
    ((down.atan2(right).to_degrees() - angle) / 360.0).rem_euclid(1.0)
}

/// With the settings of clips, and those at the ends of Arena's sliders.
#[test]
fn a_light_goes_round_as_in_arena() {
    let card = card();
    let card = card.as_ref().unwrap();
    // Clearly wider than high: the angle is the true one, and not pressed with the layer.
    let lies = place(7.0, 5.0, 50.0, 20.0);
    for (power, least) in [
        (7.5, 0.1),
        (3.0, 0.5),
        (0.3, 0.0),
        (27.0, 0.0),
        (1.0, -0.25),
        (0.0, 0.0),
    ] {
        for angle in [0.0, 37.0, 90.0, 200.0, 333.0, -27.0, 750.0] {
            let one = Layer {
                look: swept(sweep(angle, power, least)),
                ..layer(colour([200, 200, 200, 255]), lies)
            };
            let seen = card.draw(Ground::Nothing, &[one]);
            for y in 5..25 {
                for x in 7..57 {
                    let way = way(angle, lies, x, y);
                    // On the edge itself it can be either.
                    if (0.0001..0.9999).contains(&way) {
                        let stays = (way.powf(power) + least).clamp(0.0, 1.0);
                        let stays = (stays * 200.0).round() as u8;
                        seen.is(x, y, [stays, stays, stays, 255]);
                    }
                }
            }
        }
    }
}

/// Just behind the front edge everything is seen, and just before it nothing. It goes with the clock.
#[test]
fn the_front_edge_goes_with_the_clock() {
    let card = card();
    let card = card.as_ref().unwrap();
    // To the right, below, to the left and above, each a little behind that and a little before it.
    for (angle, behind, before) in [
        (0.0, (60, 14), (60, 17)),
        (90.0, (33, 30), (30, 30)),
        (180.0, (3, 17), (3, 14)),
        (270.0, (30, 1), (33, 1)),
    ] {
        let seen = card.draw(
            Ground::Nothing,
            &[looks(WHITE, swept(sweep(angle, 7.5, 0.0)))],
        );
        let light = |(x, y): (u32, u32)| seen.at(x, y)[0];
        assert!(light(behind) > 200 && light(before) == 0, "{angle}");
    }
}

/// Only the colour goes. What is under the layer is not seen through it, and a shadow has the shape that it had.
#[test]
fn what_a_layer_covers_stays_under_a_light() {
    let card = card();
    let card = card.as_ref().unwrap();
    let half = card.picture([4, 4], Form::Straight, |_, _| [200, 100, 0, 128]);
    let with = |sweep| {
        let look = Look {
            shadow: shadow(0.0, [1.0; 3]).map(|one| Shadow { right: 32.0, ..one }),
            ..swept(sweep)
        };
        let one = Layer {
            look,
            ..layer(half.clone(), place(4.0, 4.0, 24.0, 24.0))
        };
        card.draw(Ground::Nothing, &[one])
    };
    let (plain, lit) = (with(None), with(sweep(0.0, 7.5, 0.25)));
    for y in 4..28 {
        for x in 4..28 {
            assert_eq!(lit.at(x, y)[3], 128);
            lit.is(x + 32, y, plain.at(x + 32, y));
        }
    }
    // A quarter of it is left before the edge.
    plain.is(20, 20, [100, 50, 0, 128]);
    lit.is(20, 17, [25, 13, 0, 128]);
}

/// The same as a larger layer of which only a part is there, also when it is turned or goes on beyond its edges.
#[test]
fn a_light_can_go_around_another_point() {
    let card = card();
    let card = card.as_ref().unwrap();
    let whole = place(8.0, 4.0, 48.0, 24.0);
    let part = place(36.0, 8.0, 20.0, 16.0);
    let draw = |place: Place, middle: [f32; 2], look: Look| {
        let sweep = sweep(160.0, 3.0, 0.1).map(|one| Sweep { middle, ..one });
        let one = Layer {
            look: Look { sweep, ..look },
            ..layer(colour(WHITE), place)
        };
        card.draw(Ground::Nothing, &[one])
    };
    // The middle of the whole one lies to the left of its part.
    let middle = [(32.0 - 36.0) / 20.0, (16.0 - 8.0) / 16.0];
    let wanted = draw(whole, MIDDLE, Look::default());
    let seen = draw(part, middle, Look::default());
    let upside_down = Place {
        turn: 180.0,
        ..part
    };
    let upside_down = draw(upside_down, middle, Look::default());
    let spills = Look {
        blur: 2.0,
        spills: true,
        ..Default::default()
    };
    let spilt = draw(part, middle, spills);
    for y in 8..24 {
        for x in 36..56 {
            seen.is(x, y, wanted.at(x, y));
            upside_down.is(91 - x, 31 - y, wanted.at(x, y));
            if (40..52).contains(&x) && (12..20).contains(&y) {
                spilt.is(x, y, wanted.at(x, y));
            }
        }
    }
    assert!(wanted.at(40, 9) != wanted.at(40, 22));
}

/// The light of the layer itself goes round with it, and what scatters it makes it lighter after that.
#[test]
fn a_light_comes_after_the_bloom_and_before_the_scatter() {
    let card = card();
    let card = card.as_ref().unwrap();
    let at = |look: Look| {
        card.draw(Ground::Nothing, &[looks([102, 102, 102, 255], look)])
            .at(50, 20)
    };
    let bloom = Some(Bloom {
        from: 0.1,
        knee: 0.0,
        blur: 0.0,
        share: 1.0,
    });
    let [lit, _, _, all] = at(Look {
        bloom,
        ..Default::default()
    });
    assert!(lit > 150 && all == 255, "{lit} {all}");
    // So short a trail that only the least is left: a half.
    let half = swept(sweep(0.0, 100.0, 0.5));
    let [left, _, _, covers] = at(Look { bloom, ..half });
    assert!(
        left.abs_diff(lit / 2) <= 1 && covers == 255,
        "{left} {covers}"
    );
    let scatter = Some(Scatter {
        across: 0.0,
        down: 0.0,
        grey: [0.0; 2],
        light: [4.0; 2],
        seed: 0,
    });
    // Four times as light is more than white, and a half of that would be grey.
    assert_eq!(at(Look { scatter, ..half }), [204, 204, 204, 255]);
}

/// It covers something only as far as it is there. What is black and covers would be a dark halo.
#[test]
fn the_bloom_goes_with_the_light() {
    let card = card();
    let card = card.as_ref().unwrap();
    let square = card.picture([64, 32], Form::Straight, |x, y| {
        let is_in = (24..40).contains(&x) && (8..24).contains(&y);
        if is_in { WHITE } else { [0; 4] }
    });
    let bloom = Some(Bloom {
        from: 0.0,
        knee: 0.0,
        blur: 6.0,
        share: 1.0,
    });
    // It takes a half everywhere.
    let darker = Some(Vignette {
        rim: Rim::Oval {
            from: 0.0,
            to: 1e-3,
        },
        at: Cut::default(),
        share: 0.5,
        clears: false,
    });
    for (spills, vignette) in [(false, None), (true, None), (false, darker), (true, darker)] {
        let draw = |sweep| {
            let look = Look {
                bloom,
                spills,
                vignette,
                ..swept(sweep)
            };
            let one = Layer {
                look,
                ..layer(square.clone(), ALL)
            };
            card.draw(Ground::Nothing, &[one])
        };
        let plain = draw(None);
        // So short a trail that only the least is left: nothing, and a half.
        let [dark, half] = [0.0, 0.5].map(|least| draw(sweep(0.0, 1e4, least)));
        // Beside the square, above it and below it, and not at the edge of the light.
        for (x, y) in [(42, 10), (42, 20), (21, 10), (21, 20), (30, 6), (30, 26)] {
            let [light, _, _, covers] = plain.at(x, y);
            assert!(light > 10 && covers == light, "{x} {y}: {light} {covers}");
            dark.is(x, y, [0; 4]);
            let light = (f32::from(light) / 2.0).round() as u8;
            half.is(x, y, [light; 4]);
        }
        // The picture itself covers as before.
        dark.is(36, 20, BLACK);
        let [light, ..] = plain.at(36, 20);
        let light = (f32::from(light) / 2.0).round() as u8;
        half.is(36, 20, [light, light, light, 255]);
    }
}

/// This picture has far more light than it covers. Of what its bloom covers, a half is there when a half is seen.
#[test]
fn added_light_has_half_of_its_bloom() {
    let card = card();
    let card = card.as_ref().unwrap();
    let adds = card.picture([4, 4], Form::Drawn, |_, _| [100, 100, 100, 10]);
    let bloom = Some(Bloom {
        from: 0.1,
        knee: 0.0,
        blur: 0.0,
        share: 0.5,
    });
    let draw = |sweep| {
        let look = Look {
            bloom,
            ..swept(sweep)
        };
        let one = Layer {
            look,
            ..layer(adds.clone(), ALL)
        };
        card.draw(Ground::Nothing, &[one]).at(50, 20)
    };
    let [light, _, _, covers] = draw(None);
    // What the bloom gives, covers.
    assert!(light > 130 && covers == light - 90, "{light} {covers}");
    let [half, _, _, half_covers] = draw(sweep(0.0, 1e4, 0.5));
    assert!(half.abs_diff(light / 2) <= 1, "{half} {light}");
    let wanted = 10 + (covers - 10) / 2;
    assert!(half_covers.abs_diff(wanted) <= 1, "{half_covers} {wanted}");
}

/// The points of the picture lie elsewhere then, but not the edge of the light.
#[test]
fn a_light_is_not_scattered() {
    let card = card();
    let card = card.as_ref().unwrap();
    let scatter = Some(Scatter {
        across: 9.0,
        down: 9.0,
        grey: [0.0; 2],
        light: [1.0; 2],
        seed: 3,
    });
    let look = swept(sweep(30.0, 3.0, 0.1));
    let [plain, scattered] = [look, Look { scatter, ..look }]
        .map(|look| card.draw(Ground::Nothing, &[looks(WHITE, look)]));
    assert!(plain.0 == scattered.0);
}

/// There it has no angle. It is as to the right of it.
#[test]
fn the_middle_itself_has_a_light() {
    let card = card();
    let card = card.as_ref().unwrap();
    for (angle, wanted) in [(90.0, 191), (180.0, 128), (270.0, 64)] {
        let one = Layer {
            look: swept(sweep(angle, 1.0, 0.0)),
            ..layer(colour(WHITE), place(8.0, 4.0, 33.0, 17.0))
        };
        (card.draw(Ground::Nothing, &[one])).is(24, 12, [wanted, wanted, wanted, 255]);
    }
}

#[test]
fn a_light_without_numbers_changes_nothing() {
    let card = card();
    let card = card.as_ref().unwrap();
    let plain = card.draw(Ground::Nothing, &[looks(RED, Look::default())]);
    for wrong in [
        sweep(f32::NAN, 3.0, 0.1),
        sweep(0.0, f32::INFINITY, 0.1),
        sweep(0.0, 3.0, f32::NAN),
        sweep(0.0, 3.0, 0.1).map(|one| Sweep {
            middle: [f32::NAN, 0.5],
            ..one
        }),
        sweep(0.0, 3.0, 0.1).map(|one| Sweep {
            middle: [0.5, f32::INFINITY],
            ..one
        }),
    ] {
        let seen = card.draw(Ground::Nothing, &[looks(RED, swept(wrong))]);
        assert!(seen.0 == plain.0, "{wrong:?}");
    }
}
