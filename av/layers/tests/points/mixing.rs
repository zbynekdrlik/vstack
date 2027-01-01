//! What a layer does with what is under it, and how its colours are changed. The numbers of the modes
//! are counted by hand after the formulas of the W3C.

use super::*;
use layers::Blend::{Burn, Difference, Dodge, Lighten, Multiply, Overlay, SoftLight};

const READING: [Blend; 6] = [Multiply, Overlay, SoftLight, Dodge, Burn, Difference];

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
        (SoftLight, [43, 196, 255], [89, 218, 255]),
        (Dodge, [85, 255, 255], [255, 255, 255]),
        (Burn, [0, 128, 255], [0, 191, 255]),
        (Difference, [51, 102, 153], [153, 0, 51]),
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

/// A quarter is where the curve of the soft light changes.
#[test]
fn a_soft_light_follows_both_halves_of_its_curve() {
    let card = card();
    let card = card.as_ref().unwrap();
    for (under, wanted) in [(13, 45), (26, 77), (64, 128), (77, 140)] {
        let layers = [flat(grey(under)), with(SoftLight, flat(WHITE))];
        card.draw(Ground::Black, &layers).is(20, 10, grey(wanted));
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
        (SoftLight, [10, 114, 0, 0, 255, 255]),
        (Dodge, [51, 255, 0, 0, 255, 255]),
        (Burn, [0, 51, 0, 0, 255, 255]),
        (Difference, [51, 204, 0, 255, 255, 0]),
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
        (SoftLight, [89, 196, 116, 255]),
        (Dodge, [255, 255, 191, 255]),
        (Burn, [0, 128, 0, 255]),
        (Difference, [153, 102, 102, 255]),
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

/// Its share and what it covers count before the larger number is taken.
#[test]
fn the_lighter_one_is_looked_for_after_the_share() {
    let card = card();
    let card = card.as_ref().unwrap();
    let half = |layer| Layer {
        share: Share::of(1, 2),
        ..layer
    };
    let white = || half(with(Lighten, flat(WHITE)));
    for (under, wanted) in [(51, 128), (204, 204)] {
        let seen = card.draw(Ground::Black, &[flat(grey(under)), white()]);
        seen.is(20, 10, grey(wanted));
    }
    // Two halves cover three quarters, but the larger number of both is a half.
    let seen = card.draw(Ground::Nothing, &[half(flat(WHITE)), white()]);
    seen.is(20, 10, [128, 128, 128, 191]);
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

/// Hue, tint, saturation, contrast, brightness, invert, vignette.
#[test]
fn the_colours_are_changed_in_their_order() {
    let card = card();
    let card = card.as_ref().unwrap();
    let plain = Look::default();
    for (look, wanted) in [
        // Green is lighter than red, and the tint shows that.
        (
            Look {
                hue: 120.0,
                tint: Some([1.0; 3]),
                ..plain
            },
            grey(182),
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
                    from: 0.0,
                    to: 0.001,
                    share: 1.0,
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
