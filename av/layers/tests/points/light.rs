//! What is dark becomes clear, and what is bright shines.

use super::*;
use layers::{Mask, MaskBy};

fn grey(light: u8) -> [u8; 4] {
    [light, light, light, 255]
}

fn clear(from: f32, to: f32) -> Look {
    Look {
        clear: Some(Clear { from, to }),
        ..Default::default()
    }
}

fn bloom(from: f32, knee: f32, blur: f32, share: f32) -> Look {
    Look {
        bloom: Some(Bloom {
            from,
            knee,
            blur,
            share,
        }),
        ..Default::default()
    }
}

#[test]
fn what_is_dark_becomes_clear() {
    let card = card();
    let card = card.as_ref().unwrap();
    for (of, from, to, covers) in [
        (grey(51), 0.2, 0.8, 0.0),
        (grey(20), 0.2, 0.8, 0.0),
        (grey(102), 0.2, 0.8, 1.0 / 3.0),
        (grey(153), 0.2, 0.8, 2.0 / 3.0),
        (grey(204), 0.2, 0.8, 1.0),
        (WHITE, 0.2, 0.8, 1.0),
        // By how light a colour is.
        (RED, 0.0, 1.0, 0.3),
        (GREEN, 0.0, 1.0, 0.59),
        (BLUE, 0.0, 1.0, 0.11),
        // The other way round: what is light goes.
        (grey(51), 0.8, 0.2, 1.0),
        (grey(102), 0.8, 0.2, 2.0 / 3.0),
        (WHITE, 0.8, 0.2, 0.0),
        // All or nothing.
        (grey(127), 0.5, 0.5, 0.0),
        (grey(129), 0.5, 0.5, 1.0),
    ] {
        let picture = card.picture([4, 4], Form::Opaque, |_, _| of);
        for picture in [picture, colour(of)] {
            let layers = [Layer {
                look: clear(from, to),
                ..layer(picture, ALL)
            }];
            let seen = card.draw(Ground::Nothing, &layers);
            let expected = of.map(|n| (f32::from(n) * covers).round() as u8);
            seen.is(20, 10, expected);
        }
    }
    // A third is left of a grey of 0.4, also where it covers a half already, and less than a third stays.
    for (covers, wanted) in [(128, [34, 34, 34, 85]), (51, [20, 20, 20, 51])] {
        let picture = card.picture([4, 4], Form::Straight, |_, _| [102, 102, 102, covers]);
        let layers = [Layer {
            look: clear(0.2, 0.8),
            ..layer(picture, ALL)
        }];
        card.draw(Ground::Nothing, &layers).is(20, 10, wanted);
    }
}

/// A number that is none says nothing.
#[test]
fn what_has_no_numbers_stays_as_it_is() {
    let card = card();
    let card = card.as_ref().unwrap();
    let (nan, far) = (f32::NAN, f32::INFINITY);
    for (from, to) in [(nan, 1.0), (0.0, nan), (far, 1.0), (0.0, far), (-far, far)] {
        let layers = [Layer {
            look: clear(from, to),
            ..flat(grey(102))
        }];
        let seen = card.draw(Ground::Nothing, &layers);
        seen.is(20, 10, grey(102));
    }
}

/// Of a picture that is white on its right half and black on its left.
fn halves(card: &Card) -> Picture {
    card.picture(
        [64, 32],
        Form::Opaque,
        |x, _| if x < 32 { BLACK } else { WHITE },
    )
}

/// Not by the colours that the look makes of it.
#[test]
fn what_becomes_clear_is_dark_in_the_picture() {
    let card = card();
    let card = card.as_ref().unwrap();
    let look = Look {
        invert: [1.0; 3],
        ..clear(0.0, 1.0)
    };
    let layers = [
        flat(GREEN),
        Layer {
            look,
            ..layer(halves(card), ALL)
        },
    ];
    let seen = card.draw(Ground::Black, &layers);
    seen.is(8, 10, GREEN);
    seen.is(56, 10, BLACK);
}

#[test]
fn a_blur_and_a_shadow_come_after_what_became_clear() {
    let card = card();
    let card = card.as_ref().unwrap();
    let look = Look {
        blur: 8.0,
        ..clear(0.0, 1.0)
    };
    let blurred = Layer {
        look,
        ..layer(halves(card), ALL)
    };
    let seen = card.draw(Ground::Nothing, &[blurred]);
    seen.is(10, 10, [0; 4]);
    seen.is(54, 10, WHITE);
    for x in 26..38 {
        // Nothing of the black is mixed into the white, and it becomes clear only once.
        let [r, g, b, a] = seen.at(x, 10);
        assert!(r.abs_diff(a) <= 1 && g == r && b == r, "{r} {g} {b} {a}");
    }
    let middle = (seen.at(31, 10)[3], seen.at(32, 10)[3]);
    assert!(middle.0.abs_diff(127) < 20 && middle.1.abs_diff(128) < 20);
    // Two thirds of an even grey are left, and not two thirds of them again.
    let look = Look {
        blur: 8.0,
        ..clear(0.2, 0.8)
    };
    let even = card.picture([4, 4], Form::Opaque, |_, _| grey(153));
    let layers = [Layer {
        look,
        ..layer(even, ALL)
    }];
    let seen = card.draw(Ground::Nothing, &layers);
    seen.is(20, 10, [102, 102, 102, 170]);

    let look = Look {
        shadow: shadow(0.0, [1.0, 0.0, 0.0]).map(|one| Shadow { right: -8.0, ..one }),
        ..clear(0.0, 1.0)
    };
    let small = place(16.0, 8.0, 32.0, 16.0);
    let layers = [Layer {
        look,
        ..layer(halves(card), small)
    }];
    let seen = card.draw(Ground::Nothing, &layers);
    seen.is(20, 16, [0; 4]);
    seen.is(28, 16, RED);
    seen.is(36, 16, WHITE);
}

/// On an even picture a blur changes nothing, so it is only the light that is added.
#[test]
fn what_is_brighter_than_it_says_shines() {
    let card = card();
    let card = card.as_ref().unwrap();
    for (of, from, knee, share, expected) in [
        (grey(204), 0.5, 0.0, 0.5, [0.95; 3]),
        (grey(204), 0.5, 0.0, 1.0, [1.0; 3]),
        (grey(128), 0.6, 0.0, 1.0, [0.502; 3]),
        // A knee of 0.2 begins at 0.4, and at 0.8 it is the whole again.
        (grey(102), 0.6, 0.2, 1.0, [0.4; 3]),
        (grey(153), 0.6, 0.2, 1.0, [0.65; 3]),
        (grey(204), 0.6, 0.2, 0.5, [0.9; 3]),
        (grey(230), 0.6, 0.2, 0.2, [0.9623; 3]),
        // It counts how light a colour is, and its light has that colour. This one is 0.474.
        ([204, 102, 0, 255], 0.3, 0.0, 0.5, [0.9468, 0.4734, 0.0]),
        ([204, 102, 0, 255], 0.5, 0.0, 0.5, [0.8, 0.4, 0.0]),
        (BLUE, 0.2, 0.0, 1.0, [0.0, 0.0, 1.0]),
        (BLACK, 0.0, 0.0, 1.0, [0.0; 3]),
        // Nearly black is nearly black, however soft the beginning is and however deep it lies.
        (grey(1), 0.0, 0.5, 1.0, [0.008; 3]),
        (grey(1), -0.5, 0.0, 1.0, [0.008; 3]),
        (grey(3), 0.2, 0.3, 1.0, [0.012; 3]),
        (grey(3), 0.5, 1e20, 1.0, [0.012; 3]),
        // All of it shines.
        (grey(51), 0.0, 0.0, 1.0, [0.4; 3]),
    ] {
        for blur in [0.0, 6.0] {
            let picture = card.picture([4, 4], Form::Opaque, |_, _| of);
            for picture in [picture, colour(of)] {
                let layers = [Layer {
                    look: bloom(from, knee, blur, share),
                    ..layer(picture, ALL)
                }];
                let [r, g, b] = expected.map(|n: f32| (n * 255.0).round() as u8);
                let seen = card.draw(Ground::Nothing, &layers);
                for (x, y) in [(20, 10), (0, 0), (63, 31)] {
                    seen.is(x, y, [r, g, b, 255]);
                }
            }
        }
    }
}

/// A white square in the middle of what is otherwise black.
fn square(card: &Card, beside: [u8; 4]) -> Picture {
    card.picture([64, 32], Form::Straight, |x, y| {
        let inside = (28..36).contains(&x) && (12..20).contains(&y);
        if inside { WHITE } else { beside }
    })
}

#[test]
fn light_goes_as_far_as_it_says() {
    let card = card();
    let card = card.as_ref().unwrap();
    for blur in [6.0, 12.0] {
        let layers = [Layer {
            look: bloom(0.5, 0.0, blur, 1.0),
            ..layer(square(card, BLACK), ALL)
        }];
        let seen = card.draw(Ground::Black, &layers);
        seen.is(32, 16, WHITE);
        let beside: Vec<u8> = (36..64).map(|x| seen.at(x, 16)[0]).collect();
        assert!(beside.is_sorted_by(|a, b| a >= b), "{blur}: {beside:?}");
        assert!(beside[1] > 8, "{blur}: {beside:?}");
        let far = (blur * 1.25) as usize + 1;
        assert!(beside[far] <= 1, "{blur}: {beside:?}");
        // The same on all sides.
        let around = [(38, 16), (25, 16), (32, 22), (32, 9)].map(|(x, y)| seen.at(x, y)[0]);
        let (most, least) = (around.iter().max().unwrap(), around.iter().min().unwrap());
        assert!(most - least <= 2, "{blur}: {around:?}");
    }
}

/// What lies beside the part that is shown does not shine into it.
#[test]
fn only_what_is_shown_of_a_picture_shines() {
    let card = card();
    let card = card.as_ref().unwrap();
    let dark = card.picture([64, 32], Form::Opaque, |x, _| {
        if (20..40).contains(&x) { BLACK } else { WHITE }
    });
    let (from, to) = (20.0 / 64.0, 40.0 / 64.0);
    // Also shown small, where each point is made of several of the picture.
    for (left, right, width) in [(from, to, 64.0), (to, from, 64.0), (from, to, 7.0)] {
        for blur in [0.0, 12.0] {
            let layers = [Layer {
                look: bloom(0.5, 0.0, blur, 4.0),
                cut: Cut {
                    left,
                    right,
                    ..Default::default()
                },
                ..layer(dark.clone(), place(0.0, 0.0, width, 32.0))
            }];
            let seen = card.draw(Ground::Black, &layers);
            for x in 0..width as u32 {
                seen.is(x, 16, BLACK);
            }
        }
    }
}

/// A picture shown large has light that goes over from one point to the next, as the picture does.
#[test]
fn light_has_no_steps_when_a_picture_is_shown_large() {
    let card = card();
    let card = card.as_ref().unwrap();
    let line = card.picture(
        [8, 4],
        Form::Opaque,
        |x, _| if x == 4 { WHITE } else { BLACK },
    );
    let layers = [Layer {
        look: bloom(0.0, 0.0, 0.0, 1.0),
        ..layer(line, ALL)
    }];
    // One point of it is eight wide, and lies from 32 to 40.
    let seen = card.draw(Ground::Black, &layers);
    let light: Vec<u8> = (26..46).map(|x| seen.at(x, 16)[0]).collect();
    let (up, down) = light.split_at(10);
    assert!(
        up.is_sorted() && down.is_sorted_by(|a, b| a >= b),
        "{light:?}"
    );
    assert!(up.windows(2).all(|two| two[1] - two[0] < 80), "{light:?}");
    assert!(up[0] < 8 && up[9] > 240, "{light:?}");
}

/// Of a layer that is much larger than the canvas only the light that is seen is made.
#[test]
fn the_light_of_a_large_layer_lies_where_it_should() {
    let card = card();
    let card = card.as_ref().unwrap();
    let look = bloom(0.5, 0.0, 12.0, 1.0);
    let small = Layer {
        look,
        ..layer(square(card, BLACK), ALL)
    };
    let small = card.draw(Ground::Black, &[small]);
    // The same square, with 600 points to the left of it and 200 above.
    let large = card.picture([1280, 256], Form::Opaque, |x, y| {
        let inside = (628..636).contains(&x) && (212..220).contains(&y);
        if inside { WHITE } else { BLACK }
    });
    let large = Layer {
        look,
        ..layer(large, place(-600.0, -200.0, 1280.0, 256.0))
    };
    let large = card.draw(Ground::Black, &[large]);
    assert!(small.at(38, 16)[0] > 8);
    for y in 0..CANVAS[1] {
        for x in 0..CANVAS[0] {
            large.is(x, y, small.at(x, y));
        }
    }
}

/// Or the light of a thin line would go out as soon as it is spread far, because that is done in a
/// smaller picture.
#[test]
fn a_thin_line_shines_however_far_its_light_goes() {
    let card = card();
    let card = card.as_ref().unwrap();
    let line = card.picture(
        [64, 32],
        Form::Opaque,
        |x, _| if x == 32 { WHITE } else { BLACK },
    );
    for blur in [4.0, 12.0, 24.0] {
        let layers = [Layer {
            look: bloom(0.5, 0.0, blur, 4.0),
            ..layer(line.clone(), ALL)
        }];
        let seen = card.draw(Ground::Black, &layers);
        let beside = (0..64).filter(|x| *x != 32);
        let sum: f32 = beside.map(|x| f32::from(seen.at(x, 16)[0])).sum();
        // A half of it four times, without what lies on the line itself.
        let all = 255.0 * 0.5 * 4.0;
        assert!((all * 0.6..all * 1.06).contains(&sum), "{blur}: {sum}");
    }
    // Also of a picture that is shown sixteen times smaller.
    let line = card.picture([1024, 32], Form::Opaque, |x, _| {
        if x == 519 { WHITE } else { BLACK }
    });
    for blur in [4.0, 12.0, 24.0, 40.0] {
        let layers = [Layer {
            look: bloom(0.5, 0.0, blur, 40.0),
            ..layer(line.clone(), ALL)
        }];
        let seen = card.draw(Ground::Black, &layers);
        let beside = (0..64).filter(|x| *x != 32);
        let sum: f32 = beside.map(|x| f32::from(seen.at(x, 16)[0])).sum();
        let all = 255.0 * 0.5 * 40.0 / 16.0;
        assert!((all * 0.6..all * 1.1).contains(&sum), "{blur}: {sum}");
    }
}

/// Or the light would go on and off while a layer grows slowly, because a thin line lies between the points
/// that are read.
#[test]
fn the_light_of_a_thin_line_does_not_blink_while_its_layer_grows() {
    let card = card();
    let card = card.as_ref().unwrap();
    let line = card.picture([64, 32], Form::Opaque, |x, _| {
        if x == 32 { grey(180) } else { BLACK }
    });
    for (blur, share) in [
        (0.0, 0.5),
        (6.0, 2.0),
        (12.0, 4.0),
        (24.0, 8.0),
        (96.0, 40.0),
    ] {
        let light = |width| {
            let sum = |look| {
                let layers = [Layer {
                    look,
                    ..layer(line.clone(), place(0.0, 0.0, width, 32.0))
                }];
                let seen = card.draw(Ground::Black, &layers);
                (0..64).map(|x| f32::from(seen.at(x, 16)[0])).sum::<f32>()
            };
            // The line is as much wider as its layer.
            (sum(bloom(0.5, 0.0, blur, share)) - sum(Look::default())) / width
        };
        let seen: Vec<f32> = (0..48)
            .map(|step| light(52.0 + step as f32 * 0.25))
            .collect();
        let (least, most) = seen.iter().fold((f32::MAX, 0.0_f32), |(least, most), one| {
            (least.min(*one), most.max(*one))
        });
        assert!(least > 0.7 * most, "{blur}: {least} {most}, {seen:?}");
    }
}

#[test]
fn the_light_of_a_thin_line_does_not_blink_while_it_goes_further() {
    let card = card();
    let card = card.as_ref().unwrap();
    let line = card.picture(
        [64, 32],
        Form::Opaque,
        |x, _| if x == 32 { WHITE } else { BLACK },
    );
    let seen: Vec<f32> = (0..64)
        .map(|step| {
            let layers = [Layer {
                look: bloom(0.5, 0.0, 24.0 + step as f32 * 0.25, 24.0),
                ..layer(line.clone(), ALL)
            }];
            f32::from(card.draw(Ground::Black, &layers).at(36, 16)[0])
        })
        .collect();
    for pair in seen.windows(2) {
        assert!((pair[0] - pair[1]).abs() <= 0.15 * pair[0], "{seen:?}");
    }
}

/// The blur comes first: what it has made dark does not shine any more.
#[test]
fn the_light_is_that_of_the_blurred_picture() {
    let card = card();
    let card = card.as_ref().unwrap();
    let spread = |picture, blur, light| Layer {
        look: Look { blur, ..light },
        ..layer(picture, ALL)
    };
    let line = card.picture(
        [64, 32],
        Form::Opaque,
        |x, _| if x == 32 { WHITE } else { BLACK },
    );
    let plain = card.draw(
        Ground::Black,
        &[spread(line.clone(), 16.0, Look::default())],
    );
    for far in [0.0, 4.0, 16.0] {
        let light = bloom(0.5, 0.0, far, 1.0);
        let seen = card.draw(Ground::Black, &[spread(line.clone(), 16.0, light)]);
        assert!(seen.0 == plain.0, "{far}");
    }
    // The same in two steps: first a blurred picture, then its light.
    for form in [Form::Opaque, Form::Straight] {
        let light = bloom(0.4, 0.2, 8.0, 0.7);
        let of = || square(card, if form == Form::Opaque { BLACK } else { [0; 4] });
        let first = card.draw(Ground::Nothing, &[spread(of(), 5.0, Look::default())]);
        let first = card.picture(CANVAS, Form::Multiplied, |x, y| first.at(x, y));
        let wanted = card.draw(Ground::Nothing, &[spread(first, 0.0, light)]);
        let seen = card.draw(Ground::Nothing, &[spread(of(), 5.0, light)]);
        assert!(wanted.at(38, 16)[0] > 8);
        for (at, (seen, wanted)) in seen.0.iter().zip(&wanted.0).enumerate() {
            let far = seen.iter().zip(wanted).map(|(a, b)| a.abs_diff(*b));
            assert!(far.max().unwrap() <= 3, "{at}: {seen:?} and not {wanted:?}");
        }
    }
}

/// What shines beside the canvas is made too, as far away as its light comes from.
#[test]
fn light_comes_from_beside_the_canvas() {
    let card = card();
    let card = card.as_ref().unwrap();
    // A wall from 110 to 90 points to the left of the canvas.
    let wall = |finer| {
        card.picture([512 * finer, 32], Form::Opaque, |x, _| {
            if (210..230).contains(&(x / finer)) {
                WHITE
            } else {
                BLACK
            }
        })
    };
    let at = place(-320.0, 0.0, 512.0, 32.0);
    let seen = |finer, blur| {
        let look = Look {
            blur,
            ..bloom(0.5, 0.0, 160.0, 40.0)
        };
        let layers = [Layer {
            look,
            ..layer(wall(finer), at)
        }];
        card.draw(Ground::Black, &layers).at(0, 16)[0]
    };
    let sharp = seen(1, 0.0);
    assert!(sharp > 30, "{sharp}");
    // The finer one is made smaller in two steps.
    for (finer, blur) in [(1, 0.5), (16, 0.0), (16, 0.5)] {
        let other = seen(finer, blur);
        let said = format!("{finer} {blur}: {sharp} {other}");
        assert!(sharp.abs_diff(other) <= 8, "{said}");
    }
}

/// Wherever a thin line lies, its light is as bright, also when it goes much further than the canvas.
#[test]
fn a_thin_line_shines_wherever_it_lies() {
    let card = card();
    let card = card.as_ref().unwrap();
    let seen = [512, 531, 549, 567].map(|at| {
        let line = card.picture([1024, 32], Form::Opaque, |x, _| {
            if x == at { WHITE } else { BLACK }
        });
        let layers = [Layer {
            look: bloom(0.5, 0.0, 640.0, 2000.0),
            ..layer(line, ALL)
        }];
        card.draw(Ground::Black, &layers).at(20, 16)[0]
    });
    let (least, most) = (seen.iter().min().unwrap(), seen.iter().max().unwrap());
    assert!(*least > 8 && *most < 250 && most - least <= 2, "{seen:?}");
}

#[test]
fn light_covers_what_it_lies_on() {
    let card = card();
    let card = card.as_ref().unwrap();
    let look = bloom(0.5, 0.0, 8.0, 1.0);
    let of = |beside| Layer {
        look,
        ..layer(square(card, beside), ALL)
    };
    // Where the picture covers nothing there is light alone, multiplied by what it covers.
    let seen = card.draw(Ground::Nothing, &[of([0; 4])]);
    let [r, g, b, a] = seen.at(38, 16);
    assert!(r > 8 && [g, b, a] == [r; 3], "{r} {g} {b} {a}");
    seen.is(60, 16, [0; 4]);
    seen.is(32, 16, WHITE);
    // Over something else it is as if it were screened with it.
    let green = card.draw(Ground::Black, &[flat(GREEN), of([0; 4])]);
    green.is(38, 16, [r, 255, b, 255]);
    green.is(60, 16, GREEN);
    // Of a picture that covers a half, what shines is a half too.
    let half = card.picture([4, 4], Form::Straight, |_, _| [204, 204, 204, 128]);
    let layers = [Layer {
        look: bloom(0.5, 0.0, 4.0, 0.5),
        ..layer(half, ALL)
    }];
    card.draw(Ground::Nothing, &layers)
        .is(20, 10, [122, 122, 122, 128]);
}

/// Some programs leave a colour where their picture covers nothing.
#[test]
fn a_colour_that_covers_nothing_is_not_seen_and_does_not_shine() {
    let card = card();
    let card = card.as_ref().unwrap();
    for form in [Form::Multiplied, Form::Straight] {
        for look in [
            Look::default(),
            clear(0.0, 1.0),
            bloom(0.5, 0.0, 4.0, 1.0),
            bloom(0.0, 0.0, 0.0, 1.0),
        ] {
            let picture = card.picture([4, 4], form, |_, _| [255, 180, 200, 0]);
            let layers = [Layer {
                look,
                ..layer(picture, ALL)
            }];
            card.draw(Ground::Nothing, &layers).is(20, 10, [0; 4]);
        }
    }
}

/// The light belongs to the layer before that is mixed with what is under it.
#[test]
fn light_is_mixed_with_its_layer() {
    let card = card();
    let card = card.as_ref().unwrap();
    let shining = |blend, share| Layer {
        look: bloom(0.5, 0.0, 4.0, 0.5),
        blend,
        share,
        ..flat(grey(204))
    };
    // 0.8 and 0.15 of light.
    for (below, blend, share, expected) in [
        (grey(230), Blend::Lighten, Share::WHOLE, 242),
        (grey(250), Blend::Lighten, Share::WHOLE, 250),
        (grey(128), Blend::Multiply, Share::WHOLE, 122),
        (grey(128), Blend::Difference, Share::WHOLE, 114),
        (BLACK, Blend::Over, Share::of(1, 2), 121),
        (grey(51), Blend::Add, Share::of(1, 2), 172),
    ] {
        let seen = card.draw(Ground::Black, &[flat(below), shining(blend, share)]);
        seen.is(20, 10, grey(expected));
    }
}

#[test]
fn light_comes_after_the_colours_and_before_the_vignette() {
    let card = card();
    let card = card.as_ref().unwrap();
    let light = bloom(0.4, 0.0, 4.0, 1.0);
    let inverted = Look {
        invert: [1.0; 3],
        ..light
    };
    // 90 becomes 165, and that is 63 above 102.
    let layers = [Layer {
        look: inverted,
        ..flat(grey(90))
    }];
    card.draw(Ground::Black, &layers).is(20, 10, grey(228));
    let layers = [Layer {
        look: inverted,
        ..flat(grey(179))
    }];
    card.draw(Ground::Black, &layers).is(20, 10, grey(76));
    // Beside the middle everything is a half, the light too.
    let dark = Look {
        vignette: Some(Vignette {
            rim: Rim::Oval {
                from: -2.0,
                to: -1.0,
            },
            at: Cut::default(),
            share: 0.5,
            clears: false,
        }),
        ..light
    };
    let layers = [Layer {
        look: dark,
        ..flat(grey(153))
    }];
    card.draw(Ground::Black, &layers).is(20, 10, grey(102));
}

#[test]
fn what_became_clear_does_not_shine() {
    let card = card();
    let card = card.as_ref().unwrap();
    // Light goes, so nothing is left that could shine.
    let look = Look {
        clear: Some(Clear { from: 0.5, to: 0.4 }),
        ..bloom(0.2, 0.0, 8.0, 1.0)
    };
    let layers = [Layer {
        look,
        ..layer(square(card, BLACK), ALL)
    }];
    let seen = card.draw(Ground::Nothing, &layers);
    seen.is(32, 16, [0; 4]);
    seen.is(38, 16, BLACK);
}

#[test]
fn light_stays_inside_of_its_layer() {
    let card = card();
    let card = card.as_ref().unwrap();
    let right = card.picture(
        [32, 16],
        Form::Opaque,
        |x, _| if x < 24 { BLACK } else { WHITE },
    );
    let look = bloom(0.5, 0.0, 12.0, 1.0);
    let at = place(8.0, 8.0, 32.0, 16.0);
    let shining = Layer {
        look,
        ..layer(right, at)
    };
    let seen = card.draw(Ground::Black, std::slice::from_ref(&shining));
    assert!(seen.at(30, 16)[0] > 8);
    seen.is(40, 16, BLACK);
    seen.is(36, 7, BLACK);
    seen.is(36, 24, BLACK);
    // Nor does it go beyond its mask.
    let mask = Mask {
        picture: colour(WHITE),
        at: Cut {
            right: 0.5,
            ..Cut::default()
        },
        by: MaskBy::Light,
        inverted: true,
    };
    let masked = Layer {
        mask: Some(mask),
        ..shining.clone()
    };
    let half = card.draw(Ground::Black, &[masked]);
    half.is(23, 16, BLACK);
    half.is(30, 16, seen.at(30, 16));
    // Its soft edges are once as soft.
    let soft = Layer {
        look: Look {
            soft: [0.0, 0.0, 8.0, 0.0],
            ..look
        },
        ..shining
    };
    let soft = card.draw(Ground::Black, &[soft]);
    soft.is(36, 16, grey((255.0_f32 * 3.5 / 8.0).round() as u8));
    // 0.6 and 0.2 of light, a half less one at 3.5 points from the edge.
    let look = Look {
        soft: [0.0, 0.0, 8.0, 0.0],
        ..bloom(0.4, 0.0, 0.0, 1.0)
    };
    let even = [Layer {
        look,
        ..flat(grey(153))
    }];
    card.draw(Ground::Black, &even).is(60, 10, grey(89));
}

/// It is made by itself without its turn, and turned with its layer.
#[test]
fn light_is_turned_once() {
    let card = card();
    let card = card.as_ref().unwrap();
    let top = card.picture(
        [16, 16],
        Form::Opaque,
        |_, y| if y < 4 { WHITE } else { BLACK },
    );
    let at = |turn| Place {
        turn,
        ..place(24.0, 8.0, 16.0, 16.0)
    };
    let drawn = |turn| {
        let shining = Layer {
            look: bloom(0.5, 0.0, 6.0, 1.0),
            ..layer(top.clone(), at(turn))
        };
        card.draw(Ground::Black, &[shining])
    };
    let (straight, turned) = (drawn(0.0), drawn(90.0));
    assert!(straight.at(32, 13)[0] > 8);
    for (x, y) in [(32, 9), (32, 13), (26, 14), (32, 18), (36, 22)] {
        // Goes with the clock: what was above is on the right.
        let (from_x, from_y) = (x - 24, y - 8);
        let [here, ..] = straight.at(x, y);
        let [there, ..] = turned.at(24 + 15 - from_y, 8 + from_x);
        assert!(here.abs_diff(there) <= 2, "{x} {y}: {here} {there}");
    }
}

#[test]
fn every_layer_has_its_own_light() {
    let card = card();
    let card = card.as_ref().unwrap();
    let at = |left| place(left, 0.0, 16.0, 32.0);
    let lit = |left, of, look| Layer {
        look,
        ..layer(colour(of), at(left))
    };
    let light = bloom(0.0, 0.0, 4.0, 0.2);
    let seen = card.draw(
        Ground::Black,
        &[
            lit(0.0, [204, 0, 0, 255], light),
            lit(16.0, [0, 204, 0, 255], Look::default()),
            lit(32.0, [0, 0, 204, 255], light),
            lit(48.0, [0, 0, 180, 255], light),
        ],
    );
    seen.is(8, 10, [245, 0, 0, 255]);
    seen.is(24, 10, [0, 204, 0, 255]);
    seen.is(40, 10, [0, 0, 245, 255]);
    seen.is(56, 10, [0, 0, 216, 255]);
}

/// The light is as wide in every window as the window is, and as fine as the points there.
#[test]
fn light_is_seen_through_windows() {
    let card = card();
    let card = card.as_ref().unwrap();
    let shining = [Layer {
        look: bloom(0.5, 0.0, 12.0, 1.0),
        ..layer(square(card, BLACK), ALL)
    }];
    let whole = card.draw(Ground::Black, &shining);
    let window = Window {
        from: [32.0, 8.0, 32.0, 16.0],
        to: [0.0, 0.0, 64.0, 32.0],
    };
    let twice = card.windows(Ground::Black, &[(window, &shining)]);
    assert!(whole.at(38, 16)[0] > 8);
    for (x, y) in [(38, 16), (42, 16), (44, 12), (50, 16)] {
        let [once, ..] = whole.at(x, y);
        let [larger, ..] = twice.at((x - 32) * 2, (y - 8) * 2);
        assert!(once.abs_diff(larger) <= 12, "{x} {y}: {once} {larger}");
    }
}

#[test]
fn what_cannot_shine_changes_nothing() {
    let card = card();
    let card = card.as_ref().unwrap();
    let plain = card.draw(Ground::Black, &[layer(square(card, BLACK), ALL)]);
    for look in [
        bloom(0.5, 0.0, 8.0, 0.0),
        bloom(0.5, 0.0, 8.0, -1.0),
        bloom(0.5, 0.0, 8.0, f32::NAN),
        bloom(f32::NAN, 0.0, 8.0, 1.0),
        bloom(0.5, 0.0, 8.0, f32::INFINITY),
        bloom(-f32::INFINITY, 0.0, 8.0, 1.0),
        bloom(0.5, f32::INFINITY, 8.0, 1.0),
        bloom(0.2, 0.0, f32::INFINITY, 1.0),
        bloom(0.2, 0.0, f32::NAN, 1.0),
        bloom(1.0, 0.0, 8.0, 1.0),
        bloom(1.5, 0.3, 8.0, 1.0),
    ] {
        let layers = [Layer {
            look,
            ..layer(square(card, BLACK), ALL)
        }];
        assert!(card.draw(Ground::Black, &layers).0 == plain.0, "{look:?}");
    }
}

/// Its light stays where it is then, and white with more light is white.
#[test]
fn a_bloom_that_goes_nowhere_stays_on_its_points() {
    let card = card();
    let card = card.as_ref().unwrap();
    let plain = card.draw(Ground::Black, &[layer(square(card, BLACK), ALL)]);
    for blur in [0.0, -3.0] {
        let layers = [Layer {
            look: bloom(0.5, 0.0, blur, 1.0),
            ..layer(square(card, BLACK), ALL)
        }];
        let seen = card.draw(Ground::Black, &layers);
        // Cards do not reckon to the last digit where a point lies, so a hair of it can lie on the next one.
        let far = seen.0.iter().flatten().zip(plain.0.iter().flatten());
        let far = far.map(|(a, b)| a.abs_diff(*b)).max();
        assert!(far <= Some(1), "{blur}: {far:?}");
    }
}
