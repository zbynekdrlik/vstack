//! How light a point is decides which colour of a palette it has.

use super::*;
use layers::Palette;

fn grey(light: u8) -> [u8; 4] {
    [light, light, light, 255]
}

fn number(of: [u8; 4]) -> [f32; 3] {
    [of[0], of[1], of[2]].map(|n| f32::from(n) / 255.0)
}

fn palette(colours: &[[u8; 4]]) -> Option<Palette> {
    let colours: Vec<_> = colours.iter().map(|&of| number(of)).collect();
    Some(Palette::new(&colours).unwrap())
}

fn with(colours: &[[u8; 4]]) -> Look {
    Look {
        palette: palette(colours),
        ..Default::default()
    }
}

#[test]
fn a_palette_goes_from_its_first_colour_to_its_last() {
    let card = card();
    let card = card.as_ref().unwrap();
    // The numbers of a palette of a real scene, all nine of them.
    let gold = [
        [0, 0, 0, 255],
        [100, 71, 0, 255],
        [160, 114, 0, 255],
        [220, 157, 0, 255],
        [255, 189, 25, 255],
        [255, 198, 55, 255],
        [255, 206, 85, 255],
        [255, 215, 115, 255],
        [255, 224, 145, 255],
    ];
    for (colours, light, wanted) in [
        (&[RED, BLUE][..], 0, RED),
        (&[RED, BLUE], 51, [204, 0, 51, 255]),
        (&[RED, BLUE], 255, BLUE),
        // Three have the second in the middle.
        (&[RED, GREEN, BLUE], 51, [153, 102, 0, 255]),
        (&[RED, GREEN, BLUE], 204, [0, 102, 153, 255]),
        (&[RED, GREEN, BLUE], 255, BLUE),
        // 51 is a fifth of the way, so 1.6 of eight steps. 238 is 7.467 of them.
        (&gold, 0, BLACK),
        (&gold, 51, [136, 97, 0, 255]),
        (&gold, 238, [255, 219, 129, 255]),
        (&gold, 255, [255, 224, 145, 255]),
    ] {
        let layers = [looks(grey(light), with(colours))];
        card.draw(Ground::Black, &layers).is(20, 10, wanted);
    }
}

/// Some formats have numbers beyond white and black. The way ends at the last colour and begins at the first.
#[test]
fn nothing_lies_beyond_the_ends_of_a_palette() {
    let card = card();
    let card = card.as_ref().unwrap();
    // 2 and -1, each as a half float.
    for (light, wanted) in [(0x4000_u16, grey(102)), (0xbc00, grey(204))] {
        let usage = TextureUsages::TEXTURE_BINDING | TextureUsages::COPY_DST;
        let texture = card.texture([1, 1], TextureFormat::Rgba16Float, usage);
        let point = [light; 4].map(u16::to_le_bytes).concat();
        let (to, size) = (texture.as_image_copy(), texture.size());
        card.queue
            .write_texture(to, &point, Default::default(), size);
        let picture = Picture::new(&texture, [1, 1], Form::Opaque).unwrap();
        for colours in [&[grey(204), grey(102)][..], &[grey(204), WHITE, grey(102)]] {
            let layers = [Layer {
                look: with(colours),
                ..layer(picture.clone(), ALL)
            }];
            card.draw(Ground::Black, &layers).is(20, 10, wanted);
        }
    }
}

/// As Colorize of Resolume Arena counts it, and not as the other settings do.
#[test]
fn a_palette_counts_the_light_as_a_tint_does() {
    let card = card();
    let card = card.as_ref().unwrap();
    for (of, light) in [(RED, 92), (GREEN, 102), (BLUE, 61), (WHITE, 255)] {
        let layers = [looks(of, with(&[BLACK, WHITE]))];
        card.draw(Ground::Black, &layers)
            .is(20, 10, [light, light, light, 255]);
    }
}

#[test]
fn a_palette_leaves_what_a_picture_covers() {
    let card = card();
    let card = card.as_ref().unwrap();
    for (form, of, wanted) in [
        (Form::Straight, [255, 255, 255, 128], [0, 0, 128, 128]),
        (Form::Straight, [0, 0, 0, 128], [128, 0, 0, 128]),
        (Form::Multiplied, [128; 4], [0, 0, 128, 128]),
        // Not even the first colour is seen where nothing is.
        (Form::Straight, [0, 0, 0, 0], [0; 4]),
        (Form::Straight, [255, 255, 255, 0], [0; 4]),
        (Form::Multiplied, [0; 4], [0; 4]),
    ] {
        let look = with(&[RED, BLUE]);
        let picture = card.picture([4, 4], form, |_, _| of);
        let layers = [Layer {
            look,
            ..layer(picture, ALL)
        }];
        card.draw(Ground::Nothing, &layers).is(20, 10, wanted);
    }
}

/// After hue, vivid and tint, before saturation, contrast, brightness and invert.
#[test]
fn a_palette_has_its_place_among_the_others() {
    let card = card();
    let card = card.as_ref().unwrap();
    let blue_red = with(&[BLUE, RED]);
    for (of, look, wanted) in [
        // Green has 0.4 of the light, and red, from which it came, 0.36.
        (
            RED,
            Look {
                hue: 120.0,
                ..blue_red
            },
            [102, 0, 153, 255],
        ),
        // Red without its colour is the middle grey.
        (
            RED,
            Look {
                vivid: 0.0,
                ..blue_red
            },
            [128, 0, 128, 255],
        ),
        // A tint in grey makes the way to the last colour shorter. There it ends.
        (
            grey(51),
            Look {
                tint: Some([2.0; 3]),
                ..blue_red
            },
            [102, 0, 153, 255],
        ),
        (
            grey(204),
            Look {
                tint: Some([4.0; 3]),
                ..blue_red
            },
            RED,
        ),
        // The colours of the palette lose their colour, and not those of the picture.
        (
            WHITE,
            Look {
                saturation: 0.0,
                ..blue_red
            },
            grey(77),
        ),
        (
            BLACK,
            Look {
                contrast: 0.5,
                ..blue_red
            },
            [64, 64, 191, 255],
        ),
        (
            BLACK,
            Look {
                brightness: 0.5,
                ..blue_red
            },
            [0, 0, 128, 255],
        ),
        (
            WHITE,
            Look {
                invert: [1.0; 3],
                ..blue_red
            },
            [0, 255, 255, 255],
        ),
    ] {
        card.draw(Ground::Black, &[looks(of, look)])
            .is(20, 10, wanted);
    }
}

#[test]
fn every_layer_has_its_own_palette() {
    let card = card();
    let card = card.as_ref().unwrap();
    let of = |left, colours: Option<&[[u8; 4]]>| Layer {
        place: place(left, 0.0, 16.0, 32.0),
        ..looks(WHITE, colours.map_or_else(Look::default, with))
    };
    let layers = [
        of(0.0, Some(&[BLACK, RED])),
        of(16.0, None),
        of(32.0, Some(&[BLACK, WHITE, GREEN])),
        of(48.0, Some(&[BLACK, BLUE])),
    ];
    let drawn = card.draw(Ground::Black, &layers);
    for (x, wanted) in [(8, RED), (24, WHITE), (40, GREEN), (56, BLUE)] {
        drawn.is(x, 16, wanted);
    }
}

/// The light of a bloom comes from the colours that are seen, and a layer that is drawn alone first keeps them.
#[test]
fn the_colours_of_a_palette_shine() {
    let card = card();
    let card = card.as_ref().unwrap();
    let bloom = Some(Bloom {
        from: 0.0,
        knee: 0.0,
        blur: 0.0,
        share: 1.0,
    });
    let look = Look {
        bloom,
        ..with(&[[0, 102, 0, 255], BLACK])
    };
    // Black is a dark green, and all of that shines: twice as much.
    let layers = [flat(RED), looks(BLACK, look)];
    card.draw(Ground::Black, &layers)
        .is(20, 10, [0, 204, 0, 255]);
    let look = Look {
        blur: 2.0,
        ..with(&[GREEN, BLUE])
    };
    let layers = [flat(RED), looks(WHITE, look)];
    card.draw(Ground::Black, &layers).is(20, 10, BLUE);
}

#[test]
fn a_palette_has_two_to_nine_colours() {
    for count in 0..12 {
        let made = Palette::new(&vec![[0.5; 3]; count]);
        assert_eq!(made.is_ok(), (2..=9).contains(&count), "{count}");
    }
    for bad in [f32::NAN, f32::INFINITY, -0.01, 1.01] {
        for at in 0..3 {
            let mut colours = [[0.5; 3]; 3];
            colours[at][at] = bad;
            assert_eq!(Palette::new(&colours), Err(LayerError::Palette));
        }
    }
}
