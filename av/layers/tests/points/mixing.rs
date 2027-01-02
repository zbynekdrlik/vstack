//! What a layer does with what is under it, and how its colours are changed. The numbers of the modes
//! are counted by hand after the formulas of the W3C, and those of the soft light after Resolume Arena's.

use super::*;
use layers::Blend::{Burn, Difference, Dodge, Lighten, Multiply, Overlay, SoftLight, Sum};

const READING: [Blend; 8] = [
    Lighten, Multiply, Overlay, SoftLight, Dodge, Burn, Difference, Sum,
];

fn grey(light: u8) -> [u8; 4] {
    [light, light, light, 255]
}

fn with(blend: Blend, layer: Layer) -> Layer {
    Layer { blend, ..layer }
}

#[test]
fn each_mode_mixes_as_it_should() {
    let card = card();
    let card = card.as_ref().unwrap();
    // 0.2, 0.8 and white under a grey of 0.4, then under one of 0.8.
    let under = [51, 204, 255];
    for (blend, dark, light) in [
        (Blend::Over, [102, 102, 102], [204, 204, 204]),
        (Lighten, [102, 204, 255], [204, 204, 255]),
        (Multiply, [20, 82, 102], [41, 163, 204]),
        (Overlay, [41, 194, 255], [82, 235, 255]),
        (SoftLight, [46, 184, 230], [112, 219, 255]),
        (Dodge, [85, 255, 255], [255, 255, 255]),
        (Burn, [0, 128, 255], [0, 191, 255]),
        (Difference, [51, 102, 153], [153, 0, 51]),
        (Sum, [153, 255, 255], [255, 255, 255]),
    ] {
        for (above, wanted) in [(102, dark), (204, light)] {
            for (under, wanted) in under.into_iter().zip(wanted) {
                let layers = [flat(grey(under)), with(blend, flat(grey(above)))];
                let seen = card.draw(Ground::Black, &layers).at(20, 10);
                let near = seen[..3].iter().all(|part| part.abs_diff(wanted) <= 1);
                let said = format!("{blend:?} {above} over {under} is {seen:?} and not {wanted}");
                assert!(near && seen[3] == 255, "{said}");
            }
        }
    }
}

/// Where a formula would divide by nothing.
#[test]
fn black_and_white_mix_as_they_should() {
    let card = card();
    let card = card.as_ref().unwrap();
    // Black over grey, white over grey, black over black, white over black, black and white over white.
    for (blend, wanted) in [
        (Lighten, [51, 255, 0, 255, 255, 255]),
        (Multiply, [0, 51, 0, 0, 0, 255]),
        (Overlay, [0, 102, 0, 0, 255, 255]),
        (SoftLight, [26, 153, 0, 128, 128, 255]),
        (Dodge, [51, 255, 0, 0, 255, 255]),
        (Burn, [0, 51, 0, 0, 255, 255]),
        (Difference, [51, 204, 0, 255, 255, 0]),
        (Sum, [51, 255, 0, 255, 255, 255]),
    ] {
        let both = [(51, 0), (51, 255), (0, 0), (0, 255), (255, 0), (255, 255)];
        for ((under, above), wanted) in both.into_iter().zip(wanted) {
            let layers = [flat(grey(under)), with(blend, flat(grey(above)))];
            let seen = card.draw(Ground::Black, &layers).at(20, 10);
            let said = format!("{blend:?} {above} over {under} is {seen:?} and not {wanted}");
            assert!(seen[0].abs_diff(wanted) <= 1, "{said}");
        }
    }
}

#[test]
fn red_green_and_blue_are_mixed_each_by_itself() {
    let card = card();
    let card = card.as_ref().unwrap();
    let (under, above) = ([51, 204, 153, 255], [204, 102, 51, 255]);
    for (blend, wanted) in [
        (Lighten, [204, 204, 153, 255]),
        (Multiply, [41, 82, 31, 255]),
        (Overlay, [82, 194, 92, 255]),
        (SoftLight, [112, 184, 107, 255]),
        (Dodge, [255, 255, 191, 255]),
        (Burn, [0, 128, 0, 255]),
        (Difference, [153, 102, 102, 255]),
        (Sum, [255, 255, 204, 255]),
    ] {
        let seen = card.draw(Ground::Black, &[flat(under), with(blend, flat(above))]);
        seen.is(20, 10, wanted);
    }
}

/// What lies over nothing is not changed by it, and a half of a layer is half as much of it.
#[test]
fn a_mode_counts_only_where_both_cover_something() {
    let card = card();
    let card = card.as_ref().unwrap();
    let half = |layer| Layer {
        share: Share::of(1, 2),
        ..layer
    };
    for blend in READING {
        let layers = [with(blend, half(flat(grey(102))))];
        let seen = card.draw(Ground::Nothing, &layers);
        seen.is(20, 10, [51, 51, 51, 128]);
    }
    let multiply = || with(Multiply, flat(grey(102)));
    // Half of 0.8 * 0.4, and half of the 0.8 that was there.
    let seen = card.draw(Ground::Black, &[flat(grey(204)), half(multiply())]);
    seen.is(20, 10, grey(143));
    // The lightest there is, and then half of it: not half of something that is lighter than white.
    let dodge = half(with(Dodge, flat(grey(204))));
    card.draw(Ground::Black, &[flat(grey(204)), dodge])
        .is(20, 10, grey(230));
    let burn = half(with(Burn, flat(grey(51))));
    card.draw(Ground::Black, &[flat(grey(51)), burn])
        .is(20, 10, grey(26));
    // Half of it lies over nothing and stays 0.4, the other half is 0.8 * 0.4.
    let seen = card.draw(Ground::Nothing, &[half(flat(grey(204))), multiply()]);
    seen.is(20, 10, grey(92));
}

/// The sum is cut at white first, and then it goes as far towards that as the share and the picture say. So a faint
/// logo takes something away from a bright film, and with `Add` it does not. Measured in Arena with a white one:
/// 0.65 of what is under it and 0.353.
#[test]
fn a_share_of_a_sum_goes_towards_the_sum() {
    let card = card();
    let card = card.as_ref().unwrap();
    let share = Share::of(7, 20);
    for (above, covers, under, wanted) in [
        ([255, 255, 255], 255, 51, [122, 122, 122]),
        ([255, 255, 255], 255, 217, [230, 230, 230]),
        ([204, 102, 51], 255, 51, [122, 87, 69]),
        ([204, 102, 51], 255, 128, [172, 164, 146]),
        ([204, 102, 51], 255, 217, [230, 230, 230]),
        // A logo that covers 0.4 there goes 0.14 of the way.
        ([204, 102, 51], 102, 51, [80, 65, 58]),
        ([204, 102, 51], 102, 217, [222, 222, 222]),
    ] {
        let [red, green, blue] = above;
        let logo = card.picture([4, 4], Form::Straight, |_, _| [red, green, blue, covers]);
        let logo = Layer {
            share,
            blend: Sum,
            ..layer(logo, ALL)
        };
        let seen = card.draw(Ground::Black, &[flat(grey(under)), logo]);
        let [red, green, blue] = wanted;
        seen.is(20, 10, [red, green, blue, 255]);
    }
    // The other one stays as it is.
    let add = Layer {
        share,
        ..with(Blend::Add, flat(WHITE))
    };
    for (under, wanted) in [(51, 140), (217, 255)] {
        let seen = card.draw(Ground::Black, &[flat(grey(under)), add.clone()]);
        seen.is(20, 10, grey(wanted));
    }
}

/// A half of a lighter layer goes half of the way to it, wherever it begins. Until 2.23.0 it did so only on
/// black.
#[test]
fn a_half_of_a_lighter_layer_lightens_by_half() {
    let card = card();
    let card = card.as_ref().unwrap();
    let half = |layer| Layer {
        share: Share::of(1, 2),
        ..layer
    };
    let white = || half(with(Lighten, flat(WHITE)));
    for (under, wanted) in [(0, 128), (51, 153), (204, 230)] {
        let seen = card.draw(Ground::Black, &[flat(grey(under)), white()]);
        seen.is(20, 10, grey(wanted));
    }
    // Two halves cover three quarters.
    let seen = card.draw(Ground::Nothing, &[half(flat(WHITE)), white()]);
    seen.is(20, 10, [191; 4]);
}

/// White changes nothing when it is multiplied, wherever it lies and however it is made. What was not
/// there to be read would be seen as white, or as the grey of the case before.
#[test]
fn a_mode_finds_all_that_lies_under_it() {
    let card = card();
    let card = card.as_ref().unwrap();
    let white = card.picture([8, 8], Form::Opaque, |_, _| WHITE);
    let turned = |left, top, width, height, turn| Place {
        turn,
        ..place(left, top, width, height)
    };
    let all = [0.0, 0.0, 64.0, 32.0];
    let windows = [
        all,
        [16.0, 8.0, 32.0, 16.0],
        // Another scale across than down, and it hangs over two edges.
        [-16.0, 8.0, 48.0, 40.0],
    ]
    .map(|to| Window { from: all, to });
    let tall = Window {
        from: [0.0, 0.0, 64.0, 320.0],
        to: all,
    };
    let windows = [windows[0], windows[1], windows[2], tall];
    let mut number = 0;
    for at in [
        ALL,
        // Seen in the tall window alone.
        turned(12.0, 144.5, 40.0, 40.0, 45.0),
        turned(3.3, 4.7, 11.5, 6.2, 0.0),
        turned(-20.0, -9.0, 40.0, 22.0, 0.0),
        turned(50.0, 20.0, 40.0, 40.0, 0.0),
        turned(12.0, 12.0, 40.0, 4.0, 90.0),
        turned(20.0, 4.0, 24.0, 24.0, 45.0),
        turned(-8.0, 10.0, 70.0, 6.0, -30.0),
        turned(-300.0, -300.0, 700.0, 700.0, 10.0),
    ] {
        for blur in [0.0, 3.0] {
            let look = Look {
                blur,
                ..Default::default()
            };
            let one = Layer {
                look,
                ..layer(white.clone(), at)
            };
            for window in windows {
                number += 1;
                let under = grey(60 + (number * 67 % 190) as u8);
                let (under, over) = ([flat(under)], [with(Multiply, one.clone())]);
                let both = [(window, &under[..]), (window, &over[..])];
                let seen = card.windows(Ground::Black, &both);
                let plain = card.windows(Ground::Black, &both[..1]);
                let far = seen.0.iter().flatten().zip(plain.0.iter().flatten());
                let far = far.map(|(a, b)| a.abs_diff(*b)).max();
                // An edge is rounded twice.
                assert!(far <= Some(1), "{far:?} {at:?} {blur} {window:?}");
            }
        }
    }
}

#[test]
fn a_mode_reads_all_that_was_drawn_before_it() {
    let card = card();
    let card = card.as_ref().unwrap();
    let darker = |left| {
        with(
            Multiply,
            layer(colour(grey(102)), place(left, 0.0, 32.0, 32.0)),
        )
    };
    let last = layer(colour(RED), place(0.0, 24.0, 64.0, 8.0));
    let layers = [flat(grey(204)), darker(0.0), darker(16.0), last];
    let seen = card.draw(Ground::Black, &layers);
    for (x, wanted) in [
        (0, 82),
        (15, 82),
        (16, 33),
        (31, 33),
        (32, 82),
        (47, 82),
        (48, 204),
    ] {
        seen.is(x, 23, grey(wanted));
        seen.is(x, 24, RED);
    }
    // The lowest layer reads the ground.
    let seen = card.draw(Ground::Black, &[with(Difference, flat(grey(102)))]);
    seen.is(20, 10, grey(102));
}

#[test]
fn a_mode_reads_what_is_in_its_window() {
    let card = card();
    let card = card.as_ref().unwrap();
    let window = |left| Window {
        from: [0.0, 0.0, 64.0, 32.0],
        to: [left, 8.0, 32.0, 16.0],
    };
    let left = [flat(grey(204)), with(Multiply, flat(grey(102)))];
    let right = [flat(grey(51)), with(Difference, flat(grey(204)))];
    let seen = card.windows(
        Ground::Black,
        &[(window(0.0), &left), (window(32.0), &right)],
    );
    for (x, wanted) in [(0, 82), (31, 82), (32, 153), (63, 153)] {
        seen.is(x, 7, BLACK);
        seen.is(x, 8, grey(wanted));
        seen.is(x, 23, grey(wanted));
        seen.is(x, 24, BLACK);
    }
}

/// The textures for it are kept from one picture to the next, and nothing of the last one is seen.
#[test]
fn a_mode_begins_anew_with_every_picture() {
    let card = card();
    let card = card.as_ref().unwrap();
    let seen = card.drawn(|composer, encoder, to| {
        let first = [flat(WHITE), with(Multiply, flat(RED))];
        composer.draw(encoder, to, Ground::Black, &first);
        let small = place(8.0, 8.0, 8.0, 8.0);
        let second = [with(Difference, layer(colour(GREEN), small))];
        composer.draw(encoder, to, Ground::Black, &second);
    });
    seen.is_only([8, 8, 16, 16], GREEN);
}

/// Its shadow is laid over what is under it, and only the layer itself is mixed.
#[test]
fn the_shadow_of_a_mode_is_a_shadow() {
    let card = card();
    let card = card.as_ref().unwrap();
    let look = Look {
        shadow: Some(Shadow {
            right: 16.0,
            down: 0.0,
            blur: 0.0,
            colour: [0.0, 0.0, 1.0],
            share: Share::WHOLE,
        }),
        ..Default::default()
    };
    let over = Layer {
        look,
        ..layer(colour(grey(102)), place(8.0, 8.0, 16.0, 16.0))
    };
    let seen = card.draw(Ground::Black, &[flat(grey(204)), with(Multiply, over)]);
    seen.is(12, 12, grey(82));
    seen.is(30, 12, BLUE);
    seen.is(4, 12, grey(204));
}

#[test]
fn a_hue_goes_round_the_circle() {
    let card = card();
    let card = card.as_ref().unwrap();
    let (orange, teal) = ([204, 102, 51, 255], [51, 204, 153, 255]);
    for (of, hue, wanted) in [
        (RED, 0.0, RED),
        (RED, 60.0, [255, 255, 0, 255]),
        (RED, 120.0, GREEN),
        (RED, 180.0, [0, 255, 255, 255]),
        (RED, 240.0, BLUE),
        (RED, -120.0, BLUE),
        (RED, 480.0, GREEN),
        (RED, 360_120.0, GREEN),
        (RED, f32::INFINITY, RED),
        (RED, f32::NAN, RED),
        (GREEN, 120.0, BLUE),
        (BLUE, 120.0, RED),
        // The same numbers at other places.
        (orange, 120.0, [51, 204, 102, 255]),
        (orange, 360.0, orange),
        (teal, 120.0, [153, 51, 204, 255]),
        // Opposite: what was in the middle is as far from the other end.
        (orange, 180.0, [51, 153, 204, 255]),
        // Nothing to turn.
        (grey(102), 120.0, grey(102)),
        (BLACK, 90.0, BLACK),
    ] {
        let look = Look {
            hue,
            ..Default::default()
        };
        card.draw(Ground::Black, &[looks(of, look)])
            .is(20, 10, wanted);
    }
}

/// And no colour becomes lighter or darker by that: the largest and the smallest number go as far apart as
/// white and black let them.
#[test]
fn a_colour_becomes_more_or_less_vivid() {
    let card = card();
    let card = card.as_ref().unwrap();
    let dull = [153, 102, 128, 255];
    for (of, vivid, wanted) in [
        (dull, 1.0, dull),
        (dull, 0.5, [140, 115, 128, 255]),
        (dull, 2.0, [179, 77, 128, 255]),
        (dull, 0.0, grey(128)),
        (dull, 100.0, [255, 0, 130, 255]),
        // A light one can go only to white.
        ([230, 204, 204, 255], 2.0, [242, 191, 191, 255]),
        ([230, 204, 204, 255], 100.0, [255, 179, 179, 255]),
        ([26, 51, 26, 255], 100.0, [0, 77, 0, 255]),
        // It is as vivid as can be, and stays so.
        (RED, 3.0, RED),
        (RED, 0.5, [191, 64, 64, 255]),
        (grey(102), 5.0, grey(102)),
        (BLACK, 2.0, BLACK),
        (WHITE, 2.0, WHITE),
        // What is no number changes nothing, and less than grey is grey.
        (dull, f32::NAN, dull),
        (dull, f32::INFINITY, dull),
        (dull, -1.0, grey(128)),
    ] {
        let look = Look {
            vivid,
            ..Default::default()
        };
        let seen = card.draw(Ground::Black, &[looks(of, look)]).at(20, 10);
        let near = (0..4).all(|part| seen[part].abs_diff(wanted[part]) <= 1);
        assert!(near, "{of:?} {vivid}: {seen:?} and not {wanted:?}");
    }
}

/// What Arena does with a colour, as it was measured there: in light, and not in the numbers of the picture.
fn vibrant(of: [u8; 4], amount: f64) -> [u8; 4] {
    let light = [0, 1, 2].map(|part| (f64::from(of[part]) / 255.0).powf(2.2));
    let grey = light.iter().sum::<f64>() / 3.0;
    if grey == 0.0 {
        return of;
    }
    let least = light.into_iter().fold(1.0, f64::min);
    let wide = light.into_iter().fold(0.0, f64::max) - least;
    let low = least / grey;
    let times = if amount > 0.0 {
        1.0 + amount * low * (1.234 + 0.435 * low - wide)
    } else {
        1.0 + amount * (0.25 + 0.5 * wide)
    };
    let back = |one: f64| {
        let one = (grey + times * (one - grey)).clamp(0.0, 1.0);
        (one.powf(1.0 / 2.2) * 255.0).round() as u8
    };
    [back(light[0]), back(light[1]), back(light[2]), of[3]]
}

/// Dull colours become more vivid than those that are so already, and with less than nothing it is the other way.
#[test]
fn dull_colours_gain_the_most_from_vibrance() {
    let card = card();
    let card = card.as_ref().unwrap();
    let draw = |of, vibrance| {
        let look = Look {
            vibrance,
            ..Default::default()
        };
        card.draw(Ground::Black, &[looks(of, look)]).at(20, 10)
    };
    let all = [153, 102, 128, 255];
    for of in [
        all,
        [200, 180, 190, 255],
        [230, 120, 60, 255],
        [60, 200, 40, 255],
        [20, 30, 90, 255],
        [255, 250, 180, 255],
        [30, 20, 12, 255],
    ] {
        for amount in [1.0, 0.5, 0.1, -0.2, -0.7, -1.0] {
            let (seen, wanted) = (draw(of, amount), vibrant(of, f64::from(amount)));
            let near = (0..4).all(|part| seen[part].abs_diff(wanted[part]) <= 1);
            assert!(near, "{of:?} {amount}: {seen:?} and not {wanted:?}");
        }
        assert!(draw(of, 1.0) != of && draw(of, -1.0) != of, "{of:?}");
    }
    // Without a third number a colour is full, and a grey has nothing that could be more.
    for stays in [RED, [200, 90, 0, 255], BLACK, WHITE, grey(102)] {
        assert_eq!(draw(stays, 1.0), stays);
    }
    for stays in [BLACK, WHITE, grey(102)] {
        assert_eq!(draw(stays, -1.0), stays);
    }
    // Arena has no more than all of it, and what is no number changes nothing.
    assert_eq!(draw(all, 7.0), draw(all, 1.0));
    assert_eq!(draw(all, -7.0), draw(all, -1.0));
    for none in [0.0, f32::NAN, f32::INFINITY] {
        assert_eq!(draw(all, none), all);
    }
}

/// After vivid and before the tint and the bloom. What covers a half still does.
#[test]
fn vibrance_has_its_place_among_the_others() {
    let card = card();
    let card = card.as_ref().unwrap();
    let dull = [153, 102, 128, 255];
    let draw = |look| card.draw(Ground::Black, &[looks(dull, look)]).at(20, 10);
    let look = Look {
        vibrance: 0.8,
        ..Default::default()
    };
    let vivid = Look { vivid: 2.0, ..look };
    let (seen, wanted) = (draw(vivid), vibrant([179, 77, 128, 255], 0.8));
    let near = (0..4).all(|part| seen[part].abs_diff(wanted[part]) <= 1);
    assert!(near, "{seen:?} and not {wanted:?}");
    let tint = Some([1.0; 3]);
    let [r, g, b, _] = vibrant(dull, 0.8).map(f32::from);
    let light = (0.36 * r + 0.4 * g + 0.24 * b).round() as u8;
    let [seen, ..] = draw(Look { tint, ..look });
    assert!(seen.abs_diff(light) <= 1, "{seen} and not {light}");
    let [other, ..] = draw(Look {
        tint,
        ..Default::default()
    });
    assert!(other.abs_diff(light) > 2, "the tint alone is {other}");
    let half = card.picture([4, 4], Form::Straight, |_, _| [153, 102, 128, 128]);
    let covers = Layer {
        look,
        ..layer(half, ALL)
    };
    let covers = card.draw(Ground::Nothing, &[covers]).at(20, 10);
    let wanted = draw(look).map(|part| (f32::from(part) * 128.0 / 255.0).round() as u8);
    let near = (0..4).all(|part| covers[part].abs_diff(wanted[part]) <= 1);
    assert!(near, "{covers:?} and not {wanted:?}");
    // Its light is that of the colours it has now: as much again of them.
    let bloom = Some(Bloom {
        from: 0.0,
        knee: 0.0,
        blur: 0.0,
        share: 0.5,
    });
    let [seen, plain] = [Look { bloom, ..look }, look].map(draw);
    for part in 0..3 {
        let wanted = (1.5 * f32::from(plain[part])).min(255.0).round() as u8;
        assert!(seen[part].abs_diff(wanted) <= 2, "{seen:?} {plain:?}");
    }
}

#[test]
fn colours_become_their_opposite() {
    let card = card();
    let card = card.as_ref().unwrap();
    let of = [204, 102, 0, 255];
    for (invert, wanted) in [
        ([1.0; 3], [51, 153, 255, 255]),
        ([0.5; 3], [128, 128, 128, 255]),
        ([0.25; 3], [166, 115, 64, 255]),
        ([1.0, 0.0, 0.0], [51, 102, 0, 255]),
        ([0.0, 1.0, 0.0], [204, 153, 0, 255]),
        ([0.0, 0.0, 1.0], [204, 102, 255, 255]),
    ] {
        let look = Look {
            invert,
            ..Default::default()
        };
        card.draw(Ground::Black, &[looks(of, look)])
            .is(20, 10, wanted);
    }
    // What covers nothing stays so, and a half stays a half.
    let invert = Look {
        invert: [1.0; 3],
        ..Default::default()
    };
    let half = Layer {
        share: Share::of(1, 2),
        ..looks(BLACK, invert)
    };
    card.draw(Ground::Nothing, &[half])
        .is(20, 10, [128, 128, 128, 128]);
}

/// Hue, vivid, tint, saturation, contrast, brightness, invert, vignette.
#[test]
fn the_colours_are_changed_in_their_order() {
    let card = card();
    let card = card.as_ref().unwrap();
    let plain = Look::default();
    for (look, wanted) in [
        // Green has 0.4 of the light for a tint, and red 0.36.
        (
            Look {
                hue: 120.0,
                tint: Some([1.0; 3]),
                ..plain
            },
            grey(102),
        ),
        // Twice as light is white and no more, so a quarter of its opposite takes a quarter of it.
        (
            Look {
                brightness: 2.0,
                invert: [0.25; 3],
                ..plain
            },
            [191, 64, 64, 255],
        ),
        // The opposite of half as light, and not half of the opposite.
        (
            Look {
                brightness: 0.5,
                invert: [1.0; 3],
                ..plain
            },
            [128, 255, 255, 255],
        ),
        // Dark at the sides, also when it is inverted.
        (
            Look {
                invert: [1.0; 3],
                vignette: Some(Vignette {
                    rim: Rim::Oval {
                        from: 0.0,
                        to: 0.001,
                    },
                    at: Cut::default(),
                    share: 1.0,
                    clears: false,
                }),
                ..plain
            },
            BLACK,
        ),
    ] {
        card.draw(Ground::Black, &[looks(RED, look)])
            .is(4, 4, wanted);
    }
}
