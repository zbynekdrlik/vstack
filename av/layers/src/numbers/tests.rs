use super::*;
use crate::{Cut, Picture, Rim, Sweep, Vignette};
use bytemuck::Zeroable;

const CANVAS: [f32; 2] = [64.0, 32.0];
const VIEW: View = View {
    canvas: CANVAS,
    to: [0.0, 0.0, 64.0, 32.0],
};

fn place(left: f32, top: f32, width: f32, height: f32, turn: f32) -> Place {
    Place {
        left,
        top,
        width,
        height,
        turn,
    }
}

#[test]
fn only_what_reaches_into_the_canvas_is_drawn() {
    for (at, is_seen) in [
        (place(0.0, 0.0, 64.0, 32.0, 0.0), true),
        // Each side: a little in it, and exactly beside it.
        (place(-7.0, 4.0, 8.0, 8.0, 0.0), true),
        (place(-8.0, 4.0, 8.0, 8.0, 0.0), false),
        (place(63.0, 4.0, 8.0, 8.0, 0.0), true),
        (place(64.0, 4.0, 8.0, 8.0, 0.0), false),
        (place(4.0, -7.0, 8.0, 8.0, 0.0), true),
        (place(4.0, -8.0, 8.0, 8.0, 0.0), false),
        (place(4.0, 31.0, 8.0, 8.0, 0.0), true),
        (place(4.0, 32.0, 8.0, 8.0, 0.0), false),
        // Turned, a corner of it can reach further than its side: up to 11.3 from its middle.
        (place(-16.0, 4.0, 16.0, 16.0, 45.0), true),
        (place(-20.0, 4.0, 16.0, 16.0, 45.0), false),
        (place(67.0, 4.0, 16.0, 16.0, 45.0), true),
        (place(68.0, 4.0, 16.0, 16.0, 45.0), false),
    ] {
        assert_eq!(seen(&at, CANVAS), is_seen, "{at:?}");
    }
}

#[test]
fn only_what_can_be_brighter_shines() {
    for (from, knee, share, shines) in [
        (0.9, 0.0, 0.1, true),
        (1.0, 0.0, 0.1, false),
        (1.1, 0.2, 0.1, true),
        (1.1, 0.1, 0.1, false),
        (1.1, -0.2, 0.1, false),
        (0.9, 0.0, 0.0, false),
        (0.9, 0.0, -1.0, false),
        (0.9, 0.0, f32::NAN, false),
        (f32::NAN, 0.0, 1.0, false),
    ] {
        let bloom = Bloom {
            from,
            knee,
            blur: 8.0,
            share,
        };
        let look = Look {
            bloom: Some(bloom),
            ..Default::default()
        };
        let found = shining(&look);
        assert_eq!(found, shines.then_some(bloom), "{from} {knee} {share}");
    }
    // Black never shines, and nothing goes less far than nowhere.
    let bloom = |from, knee, blur| {
        Some(Bloom {
            from,
            knee,
            blur,
            share: 2.0,
        })
    };
    for (said, meant) in [
        (bloom(0.2, 0.3, 8.0), bloom(0.2, 0.2, 8.0)),
        (bloom(-0.5, 0.3, 8.0), bloom(0.0, 0.0, 8.0)),
        (bloom(0.5, -0.3, -8.0), bloom(0.5, 0.0, 0.0)),
        (bloom(0.5, f32::INFINITY, 8.0), None),
        (bloom(0.5, 0.0, f32::NAN), None),
    ] {
        let look = Look {
            bloom: said,
            ..Default::default()
        };
        assert_eq!(shining(&look), meant, "{said:?}");
    }
    assert_eq!(shining(&Look::default()), None);
}

#[test]
fn light_has_half_as_many_points_as_a_blur() {
    for (blur, finest, blurred, light) in [
        (48.0, 1.0, Some(4.0), 8.0),
        (6.0, 1.0, Some(1.0), 1.0),
        (6.0, 0.25, Some(0.5), 1.0),
        (0.0, 0.25, None, 0.25),
    ] {
        assert_eq!(smaller(blur, finest), blurred);
        assert_eq!(duller(blur, finest), light);
    }
}

#[test]
fn no_point_of_a_picture_is_left_out() {
    let of = |width: f32, height: f32| {
        let mut raw = Raw::zeroed();
        raw.half = [width / 2.0, height / 2.0];
        // Mirrored across.
        (raw.first, raw.last) = ([640.0, 20.0], [0.0, 340.0]);
        raw.coarsest()
    };
    assert_eq!(of(640.0, 320.0), 16.0);
    assert_eq!(of(320.0, 320.0), 8.0);
    assert_eq!(of(640.0, 80.0), 4.0);
    assert_eq!(of(1280.0, 1280.0), 32.0);
}

#[test]
fn light_becomes_smaller_in_steps() {
    let of = |wanted, most, finest| steps(wanted, most, finest).collect::<Vec<_>>();
    assert_eq!(of(8.0, 16.0, 1.0), []);
    assert_eq!(of(16.0, 16.0, 1.0), []);
    assert_eq!(of(17.0, 16.0, 1.0), [16.0]);
    assert_eq!(of(600.0, 2.0, 1.0), [2.0, 32.0, 512.0]);
    assert_eq!(of(20.0, 0.5, 4.0), [4.0]);
    // A layer so small that no number is left of half its size.
    assert_eq!(of(40.0, 0.0, 1.0), [1.0, 16.0]);
}

#[test]
fn a_place_needs_numbers_and_a_size() {
    let (nan, far) = (f32::NAN, f32::INFINITY);
    for (at, is_valid) in [
        (place(-3.0, -4.0, 0.1, 0.1, -90.0), true),
        (place(nan, 0.0, 1.0, 1.0, 0.0), false),
        (place(0.0, far, 1.0, 1.0, 0.0), false),
        (place(0.0, 0.0, far, 1.0, 0.0), false),
        (place(0.0, 0.0, 1.0, nan, 0.0), false),
        (place(0.0, 0.0, 1.0, 1.0, nan), false),
        (place(0.0, 0.0, 0.0, 1.0, 0.0), false),
        (place(0.0, 0.0, -1.0, 1.0, 0.0), false),
        (place(0.0, 0.0, 1.0, 0.0, 0.0), false),
        (place(0.0, 0.0, 1.0, -1.0, 0.0), false),
    ] {
        assert_eq!(valid(&at), is_valid, "{at:?}");
    }
}

#[test]
fn what_has_no_size_no_share_or_no_part_is_not_drawn() {
    let layer = Layer {
        picture: Picture::colour([1.0; 3]),
        ..Default::default()
    };
    let all = place(0.0, 0.0, 64.0, 32.0, 0.0);
    assert!(raw(&layer, &VIEW, &all).is_some());
    assert!(raw(&layer, &VIEW, &place(0.0, 0.0, 0.0, 32.0, 0.0)).is_none());
    let none = Layer {
        share: Share::NOTHING,
        ..layer.clone()
    };
    assert!(raw(&none, &VIEW, &all).is_none());
    for (right, bottom, is_drawn) in [
        (1.0, 1.0, true),
        (0.5, 1.0, false),
        (1.0, 0.5, false),
        // Mirrored.
        (0.4, 1.0, true),
        (1.0, 0.4, true),
        (f32::NAN, 1.0, false),
    ] {
        let cut = Cut {
            left: 0.5,
            top: 0.5,
            right,
            bottom,
        };
        let one = Layer {
            cut,
            ..layer.clone()
        };
        assert_eq!(raw(&one, &VIEW, &all).is_some(), is_drawn, "{cut:?}");
    }
    // All of it lies beside the picture, on either side.
    for [left, right] in [[1.0, 1.5], [-0.5, 0.0], [-0.5, -1.0], [2.0, 1.5]] {
        let cut = Cut {
            left,
            right,
            ..Default::default()
        };
        let none = Layer {
            cut,
            ..layer.clone()
        };
        assert!(raw(&none, &VIEW, &all).is_none(), "{cut:?}");
    }
}

#[test]
fn a_mask_lies_in_points_from_the_middle_of_its_layer() {
    let half = [32.0, 16.0];
    let of = |[left, top, right, bottom]: [f32; 4], inverted| {
        let at = Cut {
            left,
            top,
            right,
            bottom,
        };
        let picture = Picture::colour([1.0; 3]);
        let mask = Mask {
            picture,
            at,
            by: MaskBy::Light,
            inverted,
        };
        Shape::of(&mask, half)
    };
    let made = of([0.25, 0.5, 0.75, 0.75], false).unwrap();
    assert_eq!(made.edges, [-16.0, 0.0, 16.0, 8.0]);
    // Its one point is as wide as the half of the layer and as high as a quarter.
    assert_eq!(made.scale, [1.0 / 32.0, 1.0 / 8.0]);
    assert_eq!(made.middle, [0.5, 0.0]);
    // Mirrored, it lies at the same place.
    let made = of([0.75, 0.75, 0.25, 0.5], false).unwrap();
    assert_eq!(made.edges, [-16.0, 0.0, 16.0, 8.0]);
    assert_eq!(made.scale, [-1.0 / 32.0, -1.0 / 8.0]);
    assert_eq!(made.middle, [0.5, 1.0]);
    // What reaches to an edge of the layer has none there.
    let hair = [HAIR, HAIR, 1.0 - HAIR, 1.0 - HAIR];
    for at in [[0.0, 0.0, 1.0, 1.0], [-0.5, -1.0, 1.5, 3.0], hair] {
        let made = of(at, true).unwrap();
        assert_eq!(made.edges, [-AWAY, -AWAY, AWAY, AWAY]);
    }
    for at in [
        [0.5, 0.0, 0.5, 1.0],
        [0.0, 0.5, 1.0, 0.5],
        [f32::NAN, 0.0, 1.0, 1.0],
        [0.0, 0.0, 1.0, f32::INFINITY],
    ] {
        assert_eq!(of(at, false), None, "{at:?}");
        assert_eq!(of(at, true), Some(Shape::WHOLE), "{at:?}");
    }
}

#[test]
fn only_what_a_layer_can_reach_is_copied() {
    let find = |canvas, at: &Place, to| {
        let layer = Layer {
            picture: Picture::colour([1.0; 3]),
            ..Default::default()
        };
        reached(&raw(&layer, &View { canvas, to }, at).unwrap(), to)
    };
    let all = [0.0, 0.0, 64.0, 32.0];
    // At the right half of a target, twice as large across.
    let large = [64.0, 8.0, 128.0, 32.0];
    for (at, to, wanted) in [
        // Its edge covers half a point more, and there is one more on every side.
        (place(10.0, 8.0, 16.0, 4.0, 0.0), all, Some([8, 6, 20, 8])),
        (place(10.7, 8.7, 16.0, 4.0, 0.0), all, Some([9, 7, 20, 8])),
        (place(10.7, 8.7, 16.0, 4.0, 180.0), all, Some([9, 7, 20, 8])),
        (place(10.7, 8.7, 16.0, 4.0, 90.0), all, Some([15, 1, 8, 20])),
        (
            place(10.7, 8.7, 16.0, 4.0, -90.0),
            all,
            Some([15, 1, 8, 20]),
        ),
        // A square on its corner: 12 from its middle at 24.
        (
            place(16.0, 8.0, 16.0, 16.0, 45.0),
            all,
            Some([10, 2, 28, 28]),
        ),
        // Cut at the edges of the window.
        (
            place(-9.0, -9.0, 99.0, 99.0, 0.0),
            all,
            Some([0, 0, 64, 32]),
        ),
        (
            place(-9.0, -9.0, 10.0, 10.0, 0.0),
            large,
            Some([64, 8, 4, 3]),
        ),
        (
            place(60.0, 30.0, 10.0, 10.0, 0.0),
            large,
            Some([182, 36, 10, 4]),
        ),
        (place(80.0, 8.0, 8.0, 8.0, 0.0), all, None),
        (place(66.0, 8.0, 8.0, 8.0, 0.0), all, None),
        (place(8.0, -80.0, 8.0, 8.0, 0.0), all, None),
    ] {
        assert_eq!(find(CANVAS, &at, to), wanted, "{at:?}");
    }
    // Ten times smaller down than across. The edge of what is turned is then seven points of the
    // canvas wide, across too.
    let square = place(12.0, 144.5, 40.0, 40.0, 45.0);
    assert_eq!(find([64.0, 320.0], &square, all), Some([0, 12, 64, 9]));
}

#[test]
fn a_hue_is_a_part_of_the_circle() {
    for (degrees, part) in [
        (0.0, 0.0),
        (90.0, 0.25),
        (360.0, 0.0),
        (450.0, 0.25),
        (-90.0, 0.75),
        (f32::NAN, 0.0),
        (f32::INFINITY, 0.0),
    ] {
        assert_eq!(round(degrees), part, "{degrees}");
    }
    assert!((0.0..=1.0).contains(&round(1e30)));
}

/// The shader divides by the way between both.
#[test]
fn a_vignette_never_ends_before_it_begins() {
    for (to, wanted) in [(1.0, 1.0), (0.5, 0.501), (0.2, 0.501)] {
        let mut layer = Layer::default();
        layer.look.vignette = Some(Vignette {
            rim: Rim::Oval { from: 0.5, to },
            at: Cut::default(),
            share: 1.0,
            clears: false,
        });
        let raw = raw(&layer, &VIEW, &place(0.0, 0.0, 1.0, 1.0, 0.0)).unwrap();
        let wanted = Dimmed {
            numbers: [0.5, wanted, 0.0],
            middle: [0.0; 2],
            half: [0.5; 2],
            darker: 1.0,
            ..Dimmed::NONE
        };
        assert_eq!(raw.dimmed, wanted);
    }
}

#[test]
fn a_vignette_lies_where_it_says() {
    let corners = Vignette {
        rim: Rim::Corners {
            power: 0.6,
            less: 0.1,
            steep: 2.0,
        },
        at: Cut {
            left: 1.0,
            top: -0.5,
            right: -1.0,
            bottom: 1.0,
        },
        share: 0.5,
        clears: true,
    };
    let wanted = Dimmed {
        numbers: [0.6, 0.1, 2.0],
        has_corners: 1,
        middle: [-20.0, -5.0],
        half: [40.0, 15.0],
        clearer: 0.5,
        ..Dimmed::NONE
    };
    assert_eq!(Dimmed::of(&corners, [20.0, 10.0]), wanted);
    let with = |rim| Dimmed::of(&Vignette { rim, ..corners }, [20.0, 10.0]);
    let less_than_none = with(Rim::Corners {
        power: -1.0,
        less: 0.1,
        steep: 2.0,
    });
    assert_eq!(less_than_none.numbers, [0.0, 0.1, 2.0]);
    // All of the layer is outside of one with no size.
    let flat = Vignette {
        at: Cut {
            left: 0.5,
            right: 0.5,
            ..Cut::default()
        },
        ..corners
    };
    let flat = Dimmed::of(&flat, [20.0, 10.0]);
    assert_eq!((flat.middle, flat.half), ([AWAY, 0.0], [1.0, 10.0]));
    // So small it still has one.
    let small = Vignette {
        at: Cut::default(),
        ..corners
    };
    let small = Dimmed::of(&small, [1e-3, 0.9e-3]);
    assert_eq!((small.middle, small.half), ([0.0, AWAY], [1e-3, 1.0]));
}

#[test]
fn a_light_goes_around_where_it_says() {
    let good = Sweep {
        angle: 450.0,
        power: 3.0,
        least: 0.1,
        middle: [0.5, 0.5],
    };
    let wanted = Swept {
        middle: [0.0; 2],
        angle: 0.25,
        power: 3.0,
        least: 0.1,
        rest: 0.0,
    };
    assert_eq!(Swept::of(&good, [20.0, 10.0]), wanted);
    let aside = Sweep {
        middle: [-1.0, 0.75],
        power: -2.0,
        ..good
    };
    let wanted = Swept {
        middle: [-60.0, 5.0],
        power: 0.0,
        ..wanted
    };
    assert_eq!(Swept::of(&aside, [20.0, 10.0]), wanted);
    for wrong in [
        Sweep {
            angle: f32::NEG_INFINITY,
            ..good
        },
        Sweep {
            power: f32::NAN,
            ..good
        },
        Sweep {
            least: f32::INFINITY,
            ..good
        },
        // This has an end, but not in points.
        Sweep {
            middle: [0.5, f32::MAX],
            ..good
        },
    ] {
        assert_eq!(Swept::of(&wrong, [20.0, 10.0]), Swept::NONE, "{wrong:?}");
    }
}

/// It is as far as others can take a point from, whichever way they go.
#[test]
fn others_reach_so_far_for_a_point() {
    let scatter = |across, down| {
        Some(Scatter {
            across,
            down,
            grey: [0.0; 2],
            light: [1.0; 2],
            seed: 1,
        })
    };
    let wave = |angle, high, at| {
        Some(Wave {
            curve: Curve::Sine,
            angle,
            high,
            steep: 9.0,
            along: 0.0,
            at,
            goes_on: true,
        })
    };
    let twice = Cut {
        left: -1.0,
        ..Cut::default()
    };
    let apart = Some(Apart {
        right: [0.1, 0.0, 0.0],
        at: Cut::default(),
    });
    let plain = Look::default();
    for (look, wanted) in [
        (plain, 0.0),
        (
            Look {
                scatter: scatter(3.0, 1.0),
                ..plain
            },
            3.0,
        ),
        (
            Look {
                scatter: scatter(1.0, 4.0),
                ..plain
            },
            4.0,
        ),
        // 0.1 of a width of 40 or of a height of 80, and from -3/4 of that to 1/4.
        (
            Look {
                wave: wave(0.0, 0.1, Cut::default()),
                ..plain
            },
            3.0,
        ),
        (
            Look {
                wave: wave(180.0, 0.1, Cut::default()),
                ..plain
            },
            3.0,
        ),
        (
            Look {
                wave: wave(-90.0, 0.1, Cut::default()),
                ..plain
            },
            6.0,
        ),
        (
            Look {
                wave: wave(0.0, -0.2, twice),
                ..plain
            },
            12.0,
        ),
        (
            Look {
                wave: wave(0.0, f32::NAN, twice),
                ..plain
            },
            0.0,
        ),
        // From the other side.
        (Look { apart, ..plain }, 40.0),
        (
            Look {
                scatter: scatter(1.0, 4.0),
                wave: wave(0.0, 0.1, Cut::default()),
                apart,
                ..plain
            },
            47.0,
        ),
    ] {
        let found = reach(&look, [40.0, 80.0]);
        assert!((found - wanted).abs() < 1e-3, "{look:?}: {found}");
    }
}

/// The others have a program that costs less.
#[test]
fn only_what_takes_points_from_elsewhere_moves() {
    let wave = Some(Wave {
        curve: Curve::Saw,
        angle: 0.0,
        high: 0.1,
        steep: 1.0,
        along: 0.0,
        at: Cut::default(),
        goes_on: true,
    });
    let apart = Some(Apart {
        right: [0.1, 0.0, 0.0],
        at: Cut::default(),
    });
    for (wave, apart, moves) in [
        (None, None, false),
        (wave, None, true),
        (None, apart, true),
        (wave, apart, true),
    ] {
        let layer = Layer {
            look: Look {
                wave,
                apart,
                ..Default::default()
            },
            picture: Picture::colour([1.0; 3]),
            place: place(0.0, 0.0, 8.0, 8.0, 0.0),
            ..Default::default()
        };
        let raw = raw(&layer, &VIEW, &layer.place).unwrap();
        assert_eq!(raw.moves(), moves, "{wave:?} {apart:?}");
    }
}

#[test]
fn a_vignette_without_numbers_is_none() {
    let good = Vignette {
        rim: Rim::Oval { from: 0.0, to: 1.0 },
        at: Cut::default(),
        share: 1.0,
        clears: false,
    };
    assert!(Dimmed::of(&good, [20.0, 10.0]) != Dimmed::NONE);
    let corners = |power, less, steep| Vignette {
        rim: Rim::Corners { power, less, steep },
        ..good
    };
    let oval = |from, to| Vignette {
        rim: Rim::Oval { from, to },
        ..good
    };
    let at = |left, bottom| Vignette {
        at: Cut {
            left,
            bottom,
            ..Cut::default()
        },
        ..good
    };
    for wrong in [
        oval(f32::NAN, 1.0),
        oval(0.0, f32::INFINITY),
        corners(f32::NAN, 0.0, 1.0),
        corners(1.0, f32::INFINITY, 1.0),
        corners(1.0, 0.0, f32::NAN),
        at(f32::NEG_INFINITY, 1.0),
        at(0.0, f32::NAN),
        // These have an end, but not in points.
        at(f32::MAX, 1.0),
        at(0.0, f32::MIN),
        Vignette {
            share: f32::NAN,
            ..good
        },
    ] {
        assert_eq!(Dimmed::of(&wrong, [20.0, 10.0]), Dimmed::NONE, "{wrong:?}");
    }
}

#[test]
fn only_what_is_seen_of_a_shadow_is_made() {
    for (whole, wanted) in [
        // Much larger than the canvas on every side: the canvas, and what is blurred into it.
        (
            (-900.0, -500.0, 4000.0, 3000.0),
            (-64.0, -64.0, 192.0, 128.0),
        ),
        // Small: what is around it, as long as it moves only a little.
        ((20.0, 10.0, 8.0, 4.0), (0.0, 0.0, 64.0, 64.0)),
        ((21.0, 11.0, 9.0, 5.0), (0.0, 0.0, 64.0, 64.0)),
        ((60.0, 10.0, 8.0, 4.0), (0.0, 0.0, 128.0, 64.0)),
        ((-10.0, -70.0, 20.0, 90.0), (-64.0, -64.0, 128.0, 128.0)),
    ] {
        let of = |(left, top, width, height)| place(left, top, width, height, 0.0);
        assert_eq!(part(&of(whole), CANVAS, 12.0), of(wanted), "{whole:?}");
    }
    let turned = place(-900.0, -500.0, 4000.0, 3000.0, 1.0);
    assert_eq!(part(&turned, CANVAS, 12.0), turned);
}

#[test]
fn a_far_blur_is_made_in_a_smaller_picture() {
    for (blur, finest, points) in [
        (0.0, 1.0, None),
        (-1.0, 1.0, None),
        (f32::NAN, 1.0, None),
        (f32::INFINITY, 1.0, None),
        (1.0, 1.0, Some(1.0)),
        (12.0, 1.0, Some(1.0)),
        (24.0, 1.0, Some(2.0)),
        // A point of the target is a quarter of one of the canvas.
        (1.0, 0.25, Some(0.25)),
        (6.0, 0.25, Some(0.5)),
    ] {
        assert_eq!(smaller(blur, finest), points, "{blur} {finest}");
    }
}

#[test]
fn a_window_has_whole_points_and_ends_where_the_target_ends() {
    let all = [10.0, 20.0, 32.0, 8.0];
    for (to, wanted) in [
        ([0.0, 0.0, 64.0, 32.0], Some((all, [0.0, 0.0, 64.0, 32.0]))),
        // Its edges are rounded, not its size.
        ([0.4, 1.6, 64.2, 15.8], Some((all, [0.0, 2.0, 65.0, 15.0]))),
        // A quarter hangs over on the left, and a half below.
        (
            [-16.0, 16.0, 64.0, 32.0],
            Some(([18.0, 20.0, 24.0, 4.0], [0.0, 16.0, 48.0, 16.0])),
        ),
        (
            [68.0, -8.0, 64.0, 32.0],
            Some(([10.0, 22.0, 16.0, 6.0], [68.0, 0.0, 32.0, 24.0])),
        ),
        ([100.0, 0.0, 64.0, 32.0], None),
        ([-64.0, 0.0, 64.0, 32.0], None),
        ([0.0, 32.0, 64.0, 32.0], None),
        ([0.0, -32.0, 64.0, 32.0], None),
        ([0.0, 0.0, 0.4, 32.0], None),
        ([0.0, 0.0, 64.0, -1.0], None),
        ([0.0, 0.0, f32::INFINITY, 32.0], None),
        ([0.0, f32::NEG_INFINITY, 64.0, 32.0], None),
        ([0.0, 0.0, f32::NAN, 32.0], None),
    ] {
        let wanted = wanted.map(|(from, to)| Window { from, to });
        let window = Window { from: all, to };
        assert_eq!(opened(&window, [100.0, 32.0]), wanted, "{to:?}");
    }
    let to = [0.0, 0.0, 64.0, 32.0];
    for from in [
        [f32::NAN, 0.0, 8.0, 8.0],
        [0.0, f32::INFINITY, 8.0, 8.0],
        [0.0, 0.0, 0.0, 8.0],
        [0.0, 0.0, 8.0, -8.0],
        [0.0, 0.0, f32::INFINITY, 8.0],
    ] {
        let window = Window { from, to };
        assert_eq!(opened(&window, [100.0, 32.0]), None, "{from:?}");
    }
}

#[test]
fn each_picture_is_bound_once() {
    assert_eq!(
        once(["a", "b", "a", "c", "b"]),
        (vec!["a", "b", "c"], vec![0, 1, 0, 2, 1])
    );
    assert_eq!(once::<u8>([]), (vec![], vec![]));
}

#[test]
fn a_point_of_the_target_is_measured_along_the_sides_of_the_layer() {
    let view = View {
        canvas: [64.0, 32.0],
        to: [7.0, 9.0, 128.0, 128.0],
    };
    assert_eq!(view.grain(), [0.5, 0.25]);
    assert_eq!(view.finest(), 0.25);
    let layer = Layer {
        picture: Picture::colour([1.0; 3]),
        ..Default::default()
    };
    // At 45 degrees both are the middle of the squares.
    for (turn, wanted) in [
        (0.0, [0.5, 0.25]),
        (90.0, [0.25, 0.5]),
        (180.0, [0.5, 0.25]),
        (45.0, [0.395_284_7; 2]),
    ] {
        let place = place(0.0, 0.0, 8.0, 8.0, turn);
        let raw = raw(&layer, &view, &place).unwrap();
        for (seen, wanted) in raw.grain.iter().zip(wanted) {
            assert!((seen - wanted).abs() < 1e-5, "{turn}: {:?}", raw.grain);
        }
        assert_eq!(raw.canvas, view.canvas);
    }
}

#[test]
fn only_what_is_seen_of_a_layer_is_blurred() {
    let (near, whole) = ([0.0; 2], |one: [f32; 2]| (one, one));
    for (at, blur, [grain, most], (size, all), first, points) in [
        // All of it lies on the canvas, or so near that what is left out is no step of 64.
        (
            place(4.0, 4.0, 40.0, 20.0, 0.0),
            4.0,
            [1.0, 4096.0],
            whole([40.0, 20.0]),
            near,
            [1.0, 1.0],
        ),
        (
            place(-20.0, -9.0, 40.0, 20.0, 30.0),
            4.0,
            [1.0, 4096.0],
            whole([40.0, 20.0]),
            near,
            [1.0, 1.0],
        ),
        // 300 lie before the canvas, and the blur comes from 10 of them.
        (
            place(-300.0, 0.0, 1000.0, 32.0, 0.0),
            10.0,
            [1.0, 4096.0],
            ([128.0, 32.0], [1000.0, 32.0]),
            [256.0, 0.0],
            [1.0, 1.0],
        ),
        // It ends one point before a step, and the one beside it is needed.
        (
            place(-300.0, 0.0, 1000.0, 32.0, 0.0),
            19.0,
            [1.0, 4096.0],
            ([192.0, 32.0], [1000.0, 32.0]),
            [256.0, 0.0],
            [1.0, 1.0],
        ),
        (
            place(0.0, -300.0, 64.0, 1000.0, 0.0),
            10.0,
            [1.0, 4096.0],
            ([64.0, 128.0], [64.0, 1000.0]),
            [0.0, 256.0],
            [1.0, 1.0],
        ),
        // The same one, standing on its side: what is seen of it lies along its other side.
        (
            place(-468.0, 0.0, 1000.0, 32.0, 90.0),
            10.0,
            [1.0, 4096.0],
            ([128.0, 32.0], [1000.0, 32.0]),
            [448.0, 0.0],
            [1.0, 1.0],
        ),
        // Four times as fine, and the size of a point is rounded so that they fit.
        (
            place(-300.0, 0.0, 1000.1, 32.0, 0.0),
            2.0,
            [0.25, 4096.0],
            ([320.0, 128.0], [4001.0, 128.0]),
            [1152.0, 0.0],
            [1000.1 / 4001.0, 0.25],
        ),
        // All of it has as many points as there may be, and a little more than most of it is seen.
        (
            place(0.0, 0.0, 256.0, 32.0, 0.0),
            140.0,
            [1.0, 256.0],
            ([256.0, 32.0], [256.0, 32.0]),
            near,
            [1.0, 1.0],
        ),
        // A little too large: as coarse as all of it has to be, and no coarser.
        (
            place(0.0, 0.0, 300.0, 32.0, 0.0),
            140.0,
            [1.0, 256.0],
            ([192.0, 28.0], [256.0, 28.0]),
            near,
            [300.0 / 256.0, 32.0 / 28.0],
        ),
        // What is seen would have more points than there may be: 64 and two blurs in 128.
        (
            place(-300.0, 0.0, 1000.0, 32.0, 0.0),
            96.0,
            [1.0, 260.0],
            ([192.0, 16.0], [500.0, 16.0]),
            [64.0, 0.0],
            [2.0, 2.0],
        ),
    ] {
        let wanted = Blurred {
            grain: points,
            first,
            size,
            whole: all,
        };
        assert_eq!(
            blurred(&at, CANVAS, blur, grain, most),
            Some(wanted),
            "{at:?}"
        );
    }
}

#[test]
fn the_canvas_is_measured_along_the_sides_of_a_place() {
    for (turn, wanted) in [
        (0.0, [[-10.0, 54.0], [-20.0, 12.0]]),
        (90.0, [[-5.0, 27.0], [-29.0, 35.0]]),
        (45.0, [[-18.891, 48.991], [-36.719, 31.163]]),
    ] {
        let reach = within(&place(10.0, 20.0, 40.0, 10.0, turn), CANVAS);
        for (seen, wanted) in reach.iter().flatten().zip(wanted.iter().flatten()) {
            assert!((seen - wanted).abs() < 1e-3, "{turn}: {reach:?}");
        }
    }
}

#[test]
fn what_lies_further_away_than_its_blur_is_not_made() {
    for (at, is_made) in [
        (place(70.0, 4.0, 100.0, 8.0, 0.0), true),
        (place(72.0, 4.0, 100.0, 8.0, 0.0), false),
        (place(4.0, -14.0, 8.0, 8.0, 0.0), true),
        (place(4.0, -18.0, 8.0, 8.0, 0.0), false),
        // The circle around it reaches the canvas, and it does not.
        (place(-60.0, -60.0, 100.0, 10.0, -45.0), false),
        (place(f32::NAN, 0.0, 8.0, 8.0, 0.0), false),
        (place(0.0, 0.0, f32::INFINITY, 8.0, 0.0), false),
    ] {
        let made = blurred(&at, CANVAS, 8.0, 1.0, 4096.0);
        assert_eq!(made.is_some(), is_made, "{at:?} {made:?}");
    }
}

/// The points of such a place cannot be told apart where it ends, and a card makes no texture without
/// a size.
#[test]
fn a_picture_without_a_size_is_not_made() {
    let far = place(-1e9, 0.0, 1_000_000_128.0, 16.0, 0.0);
    for grain in [0.5, 10.0 / 12.0, 1.0, 3.0] {
        for at in [far, Place { turn: 90.0, ..far }] {
            let made = blurred(&at, CANVAS, 10.0, grain, 4096.0);
            let has_size = made.is_none_or(|made| made.size.iter().all(|side| *side > 0.0));
            assert!(has_size, "{at:?} {grain} {made:?}");
        }
    }
}

/// The shader reads it as if all of it were there.
#[test]
fn what_is_made_of_a_blurred_picture_stays_in_its_place() {
    let mut raw = raw(&Layer::default(), &VIEW, &place(0.0, 0.0, 1.0, 1.0, 0.0)).unwrap();
    let made = Blurred {
        grain: [1.0; 2],
        first: [64.0, 0.0],
        size: [128.0, 32.0],
        whole: [1000.0, 32.0],
    };
    raw.show(&made);
    assert_eq!(raw.first, [-64.0, 0.0]);
    assert_eq!(raw.last, [936.0, 32.0]);
    assert_eq!(raw.stored, [128.0, 32.0]);
    assert_eq!((raw.half, raw.beyond), ([0.5; 2], 0.0));
}

/// What is made for it is drawn over all of it, its own picture only as far as it goes.
#[test]
fn a_layer_that_spills_is_drawn_larger() {
    let mut raw = raw(&Layer::default(), &VIEW, &place(4.0, 4.0, 16.0, 8.0, 0.0)).unwrap();
    let coarsest = raw.coarsest();
    raw.spill(3.0);
    assert_eq!((raw.half, raw.beyond, raw.within), ([11.0, 7.0], 3.0, 3.0));
    assert_eq!(raw.coarsest(), coarsest);
    let made = Blurred {
        grain: [1.0; 2],
        first: [0.0; 2],
        size: [22.0, 14.0],
        whole: [22.0, 14.0],
    };
    raw.show(&made);
    assert_eq!((raw.half, raw.beyond, raw.within), ([11.0, 7.0], 3.0, 0.0));
    assert_eq!(raw.coarsest(), READ);
}

#[test]
fn a_shadow_falls_where_its_numbers_say() {
    let shadow = Shadow {
        right: 3.0,
        down: 5.0,
        blur: 2.0,
        colour: [0.1, 0.2, 0.3],
        share: Share::of(1, 3),
    };
    assert_eq!(falling(None), None);
    assert_eq!(falling(Some(shadow)), Some(shadow));
    let sharp = Shadow {
        blur: 0.0,
        ..shadow
    };
    let less = Shadow {
        blur: -4.0,
        ..shadow
    };
    assert_eq!(falling(Some(less)), Some(sharp));
    for wrong in [
        Shadow {
            right: f32::NAN,
            ..shadow
        },
        Shadow {
            down: f32::NEG_INFINITY,
            ..shadow
        },
        Shadow {
            blur: f32::INFINITY,
            ..shadow
        },
        Shadow {
            colour: [0.0, f32::NAN, 0.0],
            ..shadow
        },
    ] {
        assert_eq!(falling(Some(wrong)), None);
    }
}

#[test]
fn a_place_grows_around_its_middle() {
    assert_eq!(
        around(&place(10.0, 20.0, 30.0, 4.0, 70.0), 5.0),
        place(5.0, 15.0, 40.0, 14.0, 70.0)
    );
}

/// Turned by a quarter with the clock, its right side is below, and its lower one at the left.
#[test]
fn a_shadow_falls_along_the_sides_of_a_turned_layer() {
    let shadow = Shadow {
        right: 3.0,
        down: 5.0,
        blur: 2.0,
        colour: [0.1, 0.2, 0.3],
        share: Share::of(1, 3),
    };
    let turned = along_sides(&shadow, 90.0);
    assert!((turned.right - 5.0).abs() < 1e-5 && (turned.down + 3.0).abs() < 1e-5);
    let same = Shadow {
        right: 3.0,
        down: 5.0,
        ..turned
    };
    assert_eq!(same, shadow);
}

#[test]
fn a_grid_has_only_the_points_that_count() {
    let of = |across, down, step, width| {
        let look = Look {
            coarse: Some(Coarse {
                across,
                down,
                step,
                width,
            }),
            ..Default::default()
        };
        coarse(&look).map(|grid| (grid.step, grid.count, grid.wide, grid.far()))
    };
    let some = |step, count, wide, far| Some((step, count, wide, far));
    assert_eq!(
        of(100.0, 50.0, 6.0, 1.0),
        some(6.0, [16.0, 8.0], [16.0, 8.0], 96.0)
    );
    // 2.62 times as far as it is wide.
    assert_eq!(
        of(20.0, 40.0, 2.0, 0.25),
        some(2.0, [6.0, 13.0], [2.5, 5.0], 26.0)
    );
    // Three steps of a third are one.
    assert_eq!(
        of(3.0 * 1.1, 0.0, 1.1, 1.0),
        some(1.1, [3.0, 0.0], [3.0, 0.0], 3.0 * 1.1)
    );
    assert_eq!(
        of(900.0, 128.0, 0.5, 1.0),
        some(1.0, [128.0; 2], [128.0; 2], 128.0)
    );
    assert_eq!(of(5.0, 5.0, 6.0, 1.0), None);
    assert_eq!(of(6.0, 0.0, 6.0, 0.3), None);
    assert_eq!(of(-9.0, -9.0, 1.0, 1.0), None);
    assert_eq!(coarse(&Look::default()), None);
}
