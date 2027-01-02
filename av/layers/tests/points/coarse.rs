//! A picture that is blurred in a grid. The numbers are counted by hand: a point that is `k` of `n` steps away
//! counts exp(-(k / n)^2 / 2.08) - 0.0375 with a width of 1, in light and not in the numbers of the picture.

use super::*;

fn coarse(across: f32, down: f32, step: f32, width: f32) -> Look {
    Look {
        coarse: Some(Coarse {
            across,
            down,
            step,
            width,
        }),
        ..Default::default()
    }
}

/// White where it says so, and black elsewhere.
fn white(card: &Card, is: impl Fn(u32, u32) -> bool) -> Picture {
    card.picture(
        CANVAS,
        Form::Opaque,
        |x, y| if is(x, y) { WHITE } else { BLACK },
    )
}

fn grey(light: u8) -> [u8; 4] {
    [light, light, light, 255]
}

#[test]
fn a_line_becomes_a_grid_of_lines() {
    let card = card();
    let card = card.as_ref().unwrap();
    let seen = |picture, look| {
        let layers = [Layer {
            look,
            ..layer(picture, ALL)
        }];
        card.draw(Ground::Black, &layers)
    };
    let wanted = |away: u32| match away {
        0 => 116,
        2 => 113,
        4 => 105,
        6 => 92,
        _ => 0,
    };
    let across = seen(white(card, |x, _| x == 32), coarse(6.0, 0.0, 2.0, 1.0));
    // 7.9 points hold three steps too.
    let down = seen(white(card, |_, y| y == 16), coarse(0.0, 7.9, 2.0, 1.0));
    for x in 20..44 {
        across.is(x, 10, grey(wanted(x.abs_diff(32))));
    }
    for y in 4..28 {
        down.is(10, y, grey(wanted(y.abs_diff(16))));
    }
    // A narrow one ends before its last point: 2.62 times its width is the last that counts.
    let narrow = seen(white(card, |x, _| x == 32), coarse(20.0, 0.0, 2.0, 0.2));
    for (away, wanted) in [(0, 125), (2, 118), (4, 99), (6, 72), (8, 42), (10, 9)] {
        narrow.is(32 + away, 10, grey(wanted));
        narrow.is(32 - away, 10, grey(wanted));
        narrow.is(33 + away, 10, BLACK);
    }
    narrow.is(44, 10, BLACK);
}

/// Halfway between black and white there is half of the light, and that is not the middle grey.
#[test]
fn what_is_bright_goes_further() {
    let card = card();
    let card = card.as_ref().unwrap();
    let halves = white(card, |x, _| x >= 32);
    let layers = [Layer {
        look: coarse(20.0, 20.0, 1.0, 1.0),
        ..layer(halves, ALL)
    }];
    let seen = card.draw(Ground::Black, &layers);
    let (dark, light) = (seen.at(31, 16)[0], seen.at(32, 16)[0]);
    assert!(dark < 188 && light > 188, "{dark} {light}");
    assert!(light - dark < 12, "{dark} {light}");
    seen.is(11, 16, BLACK);
    seen.is(52, 16, WHITE);
}

#[test]
fn an_even_picture_stays_as_it_is() {
    let card = card();
    let card = card.as_ref().unwrap();
    for of in [[200, 100, 50, 255], [3, 10, 11, 255], BLACK, WHITE] {
        let even = card.picture([4, 4], Form::Opaque, |_, _| of);
        for picture in [even, colour(of)] {
            let layers = [Layer {
                look: coarse(20.0, 10.0, 3.0, 0.7),
                ..layer(picture, place(8.0, 4.0, 40.0, 20.0))
            }];
            let seen = card.draw(Ground::Black, &layers);
            seen.is_only([8, 4, 48, 24], of);
        }
    }
}

#[test]
fn what_has_no_step_to_go_changes_nothing() {
    let card = card();
    let card = card.as_ref().unwrap();
    let picture = white(card, |x, y| (x / 3 + y / 5) % 2 == 0);
    let of = |look| {
        let layers = [Layer {
            look,
            ..layer(picture.clone(), ALL)
        }];
        card.draw(Ground::Black, &layers).0
    };
    let plain = of(Look::default());
    let (nan, far) = (f32::NAN, f32::INFINITY);
    for look in [
        coarse(0.0, 0.0, 1.0, 1.0),
        coarse(4.9, 4.9, 5.0, 1.0),
        coarse(-9.0, -9.0, 1.0, 1.0),
        coarse(9.0, 9.0, 1.0, 0.0),
        coarse(9.0, 9.0, 1.0, -1.0),
        // The next point is so far away that it does not count.
        coarse(6.0, 6.0, 6.0, 0.3),
        coarse(nan, 9.0, 1.0, 1.0),
        coarse(9.0, far, 1.0, 1.0),
        coarse(9.0, 9.0, nan, 1.0),
        coarse(9.0, 9.0, 1.0, nan),
    ] {
        assert!(of(look) == plain, "{look:?}");
    }
    // A step is one point at least.
    assert!(of(coarse(3.0, 2.0, 0.0, 1.0)) == of(coarse(3.0, 2.0, 1.0, 1.0)));
}

/// On nothing as well, or the light around white letters would be darker than on black.
#[test]
fn it_covers_as_much_as_it_is_bright() {
    let card = card();
    let card = card.as_ref().unwrap();
    let line = card.picture(
        CANVAS,
        Form::Straight,
        |x, _| {
            if x == 32 { WHITE } else { [0; 4] }
        },
    );
    let layers = [Layer {
        look: coarse(6.0, 0.0, 2.0, 1.0),
        ..layer(line, ALL)
    }];
    let seen = card.draw(Ground::Nothing, &layers);
    for (x, wanted) in [(32, 116), (33, 0), (34, 113), (38, 92), (40, 0)] {
        seen.is(x, 10, [wanted; 4]);
    }
}

/// What is dark goes first, then the grid, then a blur, and what is left shines.
#[test]
fn a_coarse_picture_can_be_blurred_and_shine() {
    let card = card();
    let card = card.as_ref().unwrap();
    let line = || white(card, |x, _| x == 32);
    let with = |picture, look| {
        let layers = [Layer {
            look,
            ..layer(picture, ALL)
        }];
        card.draw(Ground::Nothing, &layers)
    };
    let grid = coarse(12.0, 4.0, 3.0, 0.8);
    let first = with(
        line(),
        Look {
            clear: Some(Clear { from: 0.0, to: 1.0 }),
            ..grid
        },
    );
    first.is(33, 10, [0; 4]);
    let first = card.picture(CANVAS, Form::Multiplied, |x, y| first.at(x, y));
    let after = Look {
        blur: 5.0,
        bloom: Some(Bloom {
            from: 0.05,
            knee: 0.0,
            blur: 4.0,
            share: 2.0,
        }),
        ..Default::default()
    };
    let wanted = with(first, after);
    let seen = with(
        line(),
        Look {
            clear: Some(Clear { from: 0.0, to: 1.0 }),
            coarse: grid.coarse,
            ..after
        },
    );
    assert!(wanted.at(32, 10)[0] > 60, "{:?}", wanted.at(32, 10));
    for (at, (seen, wanted)) in seen.0.iter().zip(&wanted.0).enumerate() {
        let far = seen.iter().zip(wanted).map(|(a, b)| a.abs_diff(*b));
        assert!(far.max().unwrap() <= 3, "{at}: {seen:?} and not {wanted:?}");
    }
}

/// The steps are points of the canvas, and what lies beside the window counts too.
#[test]
fn a_window_shows_a_part_of_the_grid() {
    let card = card();
    let card = card.as_ref().unwrap();
    // Three points wide, so its middle stays white when it is shown larger.
    let layers = [Layer {
        look: coarse(12.0, 0.0, 6.0, 1.0),
        ..layer(white(card, |x, _| x.abs_diff(32) <= 1), ALL)
    }];
    let whole = card.draw(Ground::Black, &layers);
    for (x, wanted) in [(32, 137), (38, 130), (44, 109), (41, 0), (50, 0)] {
        whole.is(x, 4, grey(wanted));
    }
    // Every point of the canvas is four here, and the line itself is not seen.
    let part = Window {
        from: [36.0, 0.0, 16.0, 8.0],
        to: [0.0, 0.0, 64.0, 32.0],
    };
    let part = card.windows(Ground::Black, &[(part, &layers)]);
    for (x, wanted) in [(38, 130), (44, 109), (41, 0), (50, 0)] {
        part.is((x - 36) * 4 + 2, 16, grey(wanted));
    }
}
